//! Injected-route dev-render E2E suite — canonical Level-4 confirm gate for
//! epic #1228 (`inject-route-dev-render`). Boots a real `zfb dev` process
//! over the `package-routes-consumer` fixture and proves the full contract:
//!
//! ## What this suite proves end-to-end
//!
//! | Test | Wave | Contract |
//! |---|---|---|
//! | `dev_e2e_static_injected_route_renders` | S3 #1231 | Static `/preset-about` serves HTML + relative-import content; `virtual:` entrypoint renders; user `pages/` wins on collision; fixture root remains a user page when no plugin owns `/` |
//! | `dev_e2e_dynamic_injected_route_renders` | S4 #1232 | `[slug]` renders two concrete URLs; `[...rest]` renders multi-segment; `[[...section]]` bare prefix AND nested AND deeply nested; root remains a user page when no root route is injected |
//! | `dev_e2e_injected_route_hmr_content_edit_refreshes` | S5 #1233 | Content edit under a watched collection re-renders a DYNAMIC injected route whose `paths()` reads the collection (HMR positive, #1227 item (h)); node_modules restart-only contract held at unit level |
//! | `dev_e2e_trailing_slash_parity` | S6 #1234 | `/preset-about` and `/preset-about/` resolve identically (static); `/preset-docs/getting-started` and `/preset-docs/getting-started/` resolve identically (dynamic) |
//! | `dev_e2e_injected_root_renders_without_user_index` | #1515 | An injected `/` renders when the fixture has no `pages/index.tsx`; a sibling injected route still renders |
//! | `dev_e2e_user_root_wins_over_injected_root` | #1515 | A user `pages/index.tsx` wins over an injected `/` in dev |
//! | `dev_and_build_e2e_confirm_zero_pages_compiled_node_modules_routes` | #1518 | A true zero-pages consumer resolves compiled root + docs routes from real pnpm-shaped node_modules, virtual `paths()`, slash-first dev, and build |
//! | `dev_and_build_e2e_well_known_routes_are_served` | #4933, #4935 | Physical and injected compiled-JS routes under a leading `/.well-known/` serve in dev, prerender in build and answer from the built Worker beside `/plain/` controls; injected `prerender: false` static and catch-all routes answer per request (query + params reflected) in dev and the Worker, are never written as static files, and survive a route-table swap; other hidden page directories stay unrouted |
//! | `dev_e2e_package_route_island_with_no_host_importer_reaches_islands_bundle` | #3011 | A package-owned injected route's `"use client"` component, reachable ONLY through the route's real entrypoint (no host `pages/` importer), is discovered by `rebundle_islands`'s seed: `/assets/islands.js` carries the component's marker and `/package-page`'s HTML references the islands bundle |
//! | `dev_e2e_package_route_only_utility_class_reaches_dev_css` | #3024 | A wind utility used ONLY inside a package-owned injected route reaches `/assets/styles.css` through the boot-frozen survivor entrypoints; the configured token marker confirms wind selection |
//! | `dev_e2e_virtual_module_only_import_reaches_islands_bundle` | #3013 (#3005 repro) | A page whose ONLY route to a `"use client"` `Widget` component is a registered plugin virtual module (`import { Widget } from "virtual:…"`, no other static import) is discovered by the islands scanner now that `build_default_islands_payload_with_bundle_options`'s `FsResolver` is wired with `.with_virtual_modules(...)`: `/assets/islands.js` carries the component and the served page stamps a matching `data-zfb-island` marker |
//!
//! ## Design decision — fixture reuse
//!
//! All tests except the #1518 zero-pages confirmation run over the
//! `package-routes-consumer` fixture (the same fixture used by
//! `build_package_routes_consumer.rs` for the build half).
//! The spec (#1234) mentions a possible `dev-loop-with-preset/` sibling, but
//! `package-routes-consumer` already carries static + dynamic + optional-
//! catchall patterns, a colliding user page (`pages/guide.tsx`), and a user
//! home (`pages/index.tsx`) for the precedence case. The injected-root case
//! removes that index at runtime when it needs an unclaimed root. Creating
//! a separate fixture would duplicate the fixture without adding coverage, so
//! the existing one is kept (minimal change, no churn).  Each test writes its
//! own `preset.mjs` (and any supporting `pkg/*.tsx`) at runtime into a fresh
//! `tempdir` copy of the fixture, so the tests are fully isolated. #1518
//! intentionally creates its consumer roots from scratch: its contract is
//! that no `pages/` directory exists at all.
//!
//! ## Determinism / spawn discipline
//!
//! Mirrors `dev_serve_e2e.rs`: ephemeral `--port 0`, own process group,
//! stdout/stderr captured to files (never pipes), `DevServerGuard`
//! group-kills on Drop, and an overall wall-clock watchdog. Readiness is
//! an HTTP poll of `GET /` after the ready banner is parsed only to learn
//! the port.
//!
//! ## Skip conditions
//!
//! Skips (does not fail) when esbuild or `node` is unavailable, or when
//! `zfb dev` exits with a known V8/esbuild skip indicator — matching the
//! `build_package_routes_consumer.rs` and `dev_serve_e2e.rs` conventions.
//!
//! ## Concurrency
//!
//! Unlike `dev_serve_e2e.rs` and friends, this file has no file-local
//! `SERIAL` mutex — its 7 spawning tests were not previously serialized
//! against EACH OTHER within this binary at all. Each now acquires
//! `zfb_test_utils::CrossBinaryE2eLock` (issue #1339), which — being a
//! real OS-level advisory file lock rather than an in-process mutex —
//! incidentally also serializes these 7 tests against each other (every
//! `acquire()` call opens its own fd on the shared lock file, and
//! `flock`/`LockFileEx` exclusion applies per open file description,
//! not per process), in addition to its primary purpose of serializing
//! against sibling e2e binaries. See
//! `zfb-test-utils/src/cross_binary_lock.rs` for the full mechanism.

#![cfg(unix)]

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zfb_test_utils::{next_sse_event_name, zfb_binary, CrossBinaryE2eLock};

/// Overall wall-clock watchdog. A clean run is boot (V8 + esbuild, slow in
/// debug) plus a handful of request-time renders.
const OVERALL_DEADLINE: Duration = Duration::from_secs(280);

/// Deadline for the ready banner + `GET /` answering 200.
const BOOT_DEADLINE: Duration = Duration::from_secs(120);

/// Per-route deadline for the served marker to appear.
const ROUTE_DEADLINE: Duration = Duration::from_secs(60);

/// Deadline for SSE live-reload events (watcher-live handshake + per-scenario
/// tick signals). Mirrors `dev_serve_e2e.rs::SSE_DEADLINE`.
const SSE_DEADLINE: Duration = Duration::from_secs(30);

const POLL_INTERVAL: Duration = Duration::from_millis(100);

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("package-routes-consumer")
}

/// `true` when `node` is on PATH (the plugin host needs it).
fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Recursive directory copy.
fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir(&entry.path(), &dst_path)?;
        } else {
            fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

/// Owns the spawned `zfb dev` process; Drop group-kills the whole tree.
struct DevServerGuard {
    child: std::process::Child,
    pgid: libc::pid_t,
}

impl DevServerGuard {
    fn try_exit_status(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().expect("try_wait on `zfb dev`")
    }
}

impl Drop for DevServerGuard {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-self.pgid, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

fn read_log(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

fn dump_logs(stdout_path: &Path, stderr_path: &Path) -> String {
    format!(
        "--- zfb dev stdout ---\n{}\n--- zfb dev stderr ---\n{}",
        read_log(stdout_path),
        read_log(stderr_path),
    )
}

/// Extract the port from `→ ready on http://localhost:PORT/` (tolerates
/// ANSI styling; identical heuristic to `dev_serve_e2e.rs`).
fn parse_ready_port(log: &str) -> Option<u16> {
    let mut rest = log;
    while let Some(idx) = rest.find("http://") {
        let candidate = &rest[idx + "http://".len()..];
        let token: &str = candidate.split_whitespace().next().unwrap_or("");
        if let Some(colon) = token.find(':') {
            let digits: String = token[colon + 1..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(port) = digits.parse() {
                return Some(port);
            }
        }
        rest = &rest[idx + "http://".len()..];
    }
    None
}

struct DevSession {
    guard: DevServerGuard,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
}

impl DevSession {
    fn logs(&self) -> String {
        dump_logs(&self.stdout_path, &self.stderr_path)
    }
}

/// Overwrite the fixture's `preset.mjs` with a preset that injects:
///
/// - `/preset-about` (static, relative TS import → renders),
/// - `/preset-virtual` (static, `virtual:` import → renders),
/// - `/guide` (collides with the user's `pages/guide.tsx` → user wins).
///
/// And register the `virtual:preset-banner` module the virtual page imports.
fn write_injected_preset(root: &Path) {
    let preset = r#"
export default {
  name: "consumer-preset-s3",
  setup({ injectRoute, addVirtualModule }) {
    addVirtualModule(
      "virtual:preset-banner",
      () => "export const banner = 'PRESET_VIRTUAL_BANNER';",
    );
    // Static route importing a relative TS module (renders + bundles).
    injectRoute("/preset-about", "./pkg/about.tsx");
    // Static route importing a virtual: module (must render too).
    injectRoute("/preset-virtual", "./pkg/virtual-page.tsx");
    // Collides with the user's pages/guide.tsx — user pages/ must win.
    injectRoute("/guide", "./pkg/guide-shadow.tsx");
  },
};
"#;
    fs::write(root.join("preset.mjs"), preset).expect("write injected preset.mjs");

    // The virtual-importing static entrypoint.
    let virtual_page = r#"
import { banner } from "virtual:preset-banner";

export default function VirtualPage() {
  return (
    <html lang="en">
      <head><title>Virtual</title></head>
      <body>
        <h1>CONSUMER_PRESET_VIRTUAL_MARKER</h1>
        <p>{banner}</p>
      </body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("virtual-page.tsx"), virtual_page)
        .expect("write pkg/virtual-page.tsx");

    // The injected /guide page that MUST lose to the user's pages/guide.tsx.
    let guide_shadow = r#"
export default function GuideShadow() {
  return (
    <html lang="en">
      <head><title>Shadow</title></head>
      <body><h1>INJECTED_GUIDE_SHADOW_MARKER</h1></body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("guide-shadow.tsx"), guide_shadow)
        .expect("write pkg/guide-shadow.tsx");
}

/// Spawn `zfb dev --port 0` over a fresh copy of the consumer fixture
/// (with the S3 injected preset), in its own process group, output to
/// files. Returns the session + the canonical root + the node_modules
/// TempDir handle (must outlive the session).
fn spawn_dev(tmp: &tempfile::TempDir) -> (DevSession, PathBuf, tempfile::TempDir) {
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    write_injected_preset(&root);

    // Symlink node_modules to the extracted embedded @takazudo tree so the
    // plugin host + JSX runtime resolve (same as build_package_routes_consumer).
    let (nm_handle, embedded_nm_path) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    std::os::unix::fs::symlink(&embedded_nm_path, root.join("node_modules"))
        .expect("symlink node_modules");

    let stdout_path = root.join(".zfb-dev-stdout.log");
    let stderr_path = root.join(".zfb-dev-stderr.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log file");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log file");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    // Control the render mode exclusively (lazy default); strip inherited
    // switches that would flip it (mirrors dev_serve_e2e.rs).
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    (
        DevSession {
            guard: DevServerGuard { child, pgid },
            stdout_path,
            stderr_path,
        },
        root,
        nm_handle,
    )
}

/// Poll `url` until the body contains `needle` with status 200. Panics
/// with logs after `deadline`.
async fn poll_until_contains(
    client: &reqwest::Client,
    url: &str,
    needle: &str,
    deadline: Duration,
    phase: &str,
    session: &DevSession,
) {
    let start = Instant::now();
    let mut last = String::from("(no response yet)");
    while start.elapsed() < deadline {
        match client.get(url).send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                if status == 200 && body.contains(needle) {
                    return;
                }
                last = format!("status {status}, body:\n{body}");
            }
            Err(e) => last = format!("request error: {e}"),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!(
        "[{phase}] GET {url} did not serve {needle:?} within {}s.\nLast: {last}\n{}",
        deadline.as_secs(),
        session.logs(),
    );
}

enum Outcome {
    Completed,
    Skipped,
}

/// Like `poll_until_contains`, but also fails fast (panics immediately) if
/// the server responds with any 3xx redirect instead of a 200.  Used for
/// trailing-slash assertions where the test client has `Policy::none()`:
/// without this guard, a 301/308 regression would silently burn through the
/// full `ROUTE_DEADLINE` before panicking with a misleading "marker not found"
/// message.
async fn poll_until_200_not_redirect(
    client: &reqwest::Client,
    url: &str,
    needle: &str,
    deadline: Duration,
    phase: &str,
    session: &DevSession,
) {
    let start = Instant::now();
    let mut last = String::from("(no response yet)");
    while start.elapsed() < deadline {
        match client.get(url).send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if (300..400).contains(&status) {
                    let location = resp
                        .headers()
                        .get("location")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("(none)")
                        .to_string();
                    panic!(
                        "[{phase}] GET {url} returned a {status} redirect to {location:?} — \
                         trailing-slash normalization regression: the dev server must serve \
                         a 200 directly for the trailing-slash variant, not redirect.\n{}",
                        session.logs(),
                    );
                }
                let body = resp.text().await.unwrap_or_default();
                if status == 200 && body.contains(needle) {
                    return;
                }
                last = format!("status {status}, body:\n{body}");
            }
            Err(e) => last = format!("request error: {e}"),
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    panic!(
        "[{phase}] GET {url} did not serve {needle:?} within {}s.\nLast: {last}\n{}",
        deadline.as_secs(),
        session.logs(),
    );
}

/// The full static-injected-route render contract against a real `zfb dev`.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_static_injected_route_renders() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[injected_e2e] node not on PATH; skipping.");
        return;
    }

    let tmp = tempfile::tempdir().expect("create tempdir for consumer fixture");
    let (mut session, _root, _nm) = spawn_dev(&tmp);
    let pgid = session.guard.pgid;

    let body = async {
        // Phase A: discover the port from the ready banner. A premature exit
        // with a V8/esbuild skip indicator → skip the whole test.
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[injected_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready \
                     banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a parseable ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("build reqwest client");

        // Phase B: readiness — GET / answers 200.
        {
            let start = Instant::now();
            loop {
                if let Ok(resp) = client.get(format!("{base}/")).send().await {
                    if resp.status().as_u16() == 200 {
                        break;
                    }
                }
                assert!(
                    start.elapsed() < BOOT_DEADLINE,
                    "GET / never answered 200 within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }

        // --- The core acceptance: static injected route renders real HTML ---

        // /preset-about: marker + the relative-import content (proof the
        // package route's `./site-meta` import bundled and rendered).
        poll_until_contains(
            &client,
            &format!("{base}/preset-about"),
            "CONSUMER_PRESET_ABOUT_MARKER",
            ROUTE_DEADLINE,
            "static injected /preset-about renders",
            &session,
        )
        .await;
        poll_until_contains(
            &client,
            &format!("{base}/preset-about"),
            "Consumer Demo",
            ROUTE_DEADLINE,
            "relative import bundled into the injected route",
            &session,
        )
        .await;

        // /preset-virtual: a `virtual:`-importing static entrypoint renders.
        poll_until_contains(
            &client,
            &format!("{base}/preset-virtual"),
            "CONSUMER_PRESET_VIRTUAL_MARKER",
            ROUTE_DEADLINE,
            "virtual:-importing static injected route renders",
            &session,
        )
        .await;
        poll_until_contains(
            &client,
            &format!("{base}/preset-virtual"),
            "PRESET_VIRTUAL_BANNER",
            ROUTE_DEADLINE,
            "virtual: module content reached the rendered injected page",
            &session,
        )
        .await;

        // --- Precedence: user pages/ wins on a colliding pattern ---

        // The preset ALSO injects /guide; the user owns pages/guide.tsx.
        // The user's marker must be served — the injected shadow must NOT.
        poll_until_contains(
            &client,
            &format!("{base}/guide"),
            "CONSUMER_USER_GUIDE_MARKER",
            ROUTE_DEADLINE,
            "user pages/ wins on a colliding injected pattern",
            &session,
        )
        .await;
        {
            let body = client
                .get(format!("{base}/guide"))
                .send()
                .await
                .expect("GET /guide")
                .text()
                .await
                .unwrap_or_default();
            assert!(
                !body.contains("INJECTED_GUIDE_SHADOW_MARKER"),
                "the injected /guide shadow must NOT win over the user page.\nbody:\n{body}\n{}",
                session.logs(),
            );
        }

        // The fixture's user home remains available because this preset does
        // not inject a root route.

        {
            let body = client
                .get(format!("{base}/"))
                .send()
                .await
                .expect("GET /")
                .text()
                .await
                .unwrap_or_default();
            assert!(
                body.contains("CONSUMER_USER_HOME_MARKER"),
                "GET / must serve the fixture's user home page.\nbody:\n{body}\n{}",
                session.logs(),
            );
        }

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] static-injected-route dev E2E did not finish within {}s — \
                 a hang, or a static injected route never rendered. Process group {pgid} \
                 will be killed.\n{}",
                OVERALL_DEADLINE.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// #3011 — package-owned injected-route islands seed
// ---------------------------------------------------------------------------

/// Write a preset that injects a static route (`/package-page`) whose
/// entrypoint wraps a `"use client"` component in `<Island>` — with NO
/// `pages/` file importing the island component at all, directly or
/// transitively. Proves `rebundle_islands` seeds the islands scanner from
/// the survivor `InjectedRouteSet` entrypoints (issue #3011: it used to pass
/// `&[]`), not only from `project_root/pages`.
fn write_islands_seed_preset(root: &Path) {
    let preset = r#"
export default {
  name: "consumer-preset-3011",
  setup({ injectRoute }) {
    injectRoute("/package-page", "./pkg/island-page.tsx");
  },
};
"#;
    fs::write(root.join("preset.mjs"), preset).expect("write injected preset.mjs");

    // The "use client" island — reachable ONLY through the injected route's
    // entrypoint below, never through any file under `pages/`.
    let island = r#""use client";

export function PackageIsland() {
  return (
    <button type="button" data-package-island-marker="package-widget">
      PACKAGE_ISLAND_WIDGET_MARKER
    </button>
  );
}
"#;
    fs::write(root.join("pkg").join("package-island.tsx"), island)
        .expect("write pkg/package-island.tsx");

    // `<Island>` (from `@takazudo/zfb`) is what stamps the `data-zfb-island`
    // marker the dev server's `body_has_islands` gate looks for
    // (`zfb-server/src/routes.rs`) before it will inject the islands
    // `<script type="module">` tag into the response HTML at all.
    let island_page = r#"
import { Island } from "@takazudo/zfb";
import { PackageIsland } from "./package-island";

export default function IslandPage() {
  return (
    <html lang="en">
      <head><title>Package Island</title></head>
      <body>
        <h1>CONSUMER_PACKAGE_ISLAND_PAGE_MARKER</h1>
        <Island when="load">
          <PackageIsland />
        </Island>
      </body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("island-page.tsx"), island_page)
        .expect("write pkg/island-page.tsx");
}

/// The core #3011 acceptance: a package-owned injected route whose
/// entrypoint imports a `"use client"` component with NO host `pages/`
/// importer must still have that component discovered by the islands
/// scanner — `GET /assets/islands.js` must contain the component's marker,
/// and `GET /package-page`'s HTML must reference the islands bundle.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_package_route_island_with_no_host_importer_reaches_islands_bundle() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[islands_seed_e2e] node not on PATH; skipping.");
        return;
    }

    let tmp = tempfile::tempdir().expect("create tempdir for consumer fixture");
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    write_islands_seed_preset(&root);

    let (nm_handle, embedded_nm_path) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    std::os::unix::fs::symlink(&embedded_nm_path, root.join("node_modules"))
        .expect("symlink node_modules");

    let stdout_path = root.join(".zfb-dev-stdout-3011.log");
    let stderr_path = root.join(".zfb-dev-stderr-3011.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    let mut session = DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path: stdout_path.clone(),
        stderr_path: stderr_path.clone(),
    };
    // `nm_handle` must outlive the dev session.
    let _nm = nm_handle;

    let body = async {
        // Phase A: discover the port from the ready banner. A premature exit
        // with a V8/esbuild skip indicator → skip the whole test.
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[islands_seed_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready \
                     banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a parseable ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("build reqwest client");

        // Phase B: readiness — GET / answers 200.
        {
            let start = Instant::now();
            loop {
                if let Ok(resp) = client.get(format!("{base}/")).send().await {
                    if resp.status().as_u16() == 200 {
                        break;
                    }
                }
                assert!(
                    start.elapsed() < BOOT_DEADLINE,
                    "GET / never answered 200 within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }

        // The core #3011 acceptance, part 1: the served islands bundle
        // contains the package-owned island's marker — proof the scanner
        // discovered a component reachable ONLY through the injected
        // route's real entrypoint, not through `project_root/pages`.
        poll_until_contains(
            &client,
            &format!("{base}/assets/islands.js"),
            "PACKAGE_ISLAND_WIDGET_MARKER",
            ROUTE_DEADLINE,
            "package-route island with no host importer reaches islands.js",
            &session,
        )
        .await;

        // The core #3011 acceptance, part 2: the injected page's own HTML
        // references the islands bundle (the `<Island>` wrapper's
        // `data-zfb-island` marker makes `serve_page` inject the `<script
        // type="module" src="/assets/islands.js">` tag).
        poll_until_contains(
            &client,
            &format!("{base}/package-page"),
            "CONSUMER_PACKAGE_ISLAND_PAGE_MARKER",
            ROUTE_DEADLINE,
            "injected /package-page renders",
            &session,
        )
        .await;
        {
            let body = client
                .get(format!("{base}/package-page"))
                .send()
                .await
                .expect("GET /package-page")
                .text()
                .await
                .unwrap_or_default();
            assert!(
                body.contains("data-zfb-island"),
                "the <Island> wrapper must stamp data-zfb-island on the rendered \
                 page.\nbody:\n{body}\n{}",
                session.logs(),
            );
            assert!(
                body.contains("/assets/islands.js"),
                "the served /package-page HTML must reference the islands bundle.\nbody:\n\
                 {body}\n{}",
                session.logs(),
            );
        }

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] package-route-island dev E2E did not finish within {}s — a hang, \
                 or the package-route island never reached the islands bundle. Process group \
                 {pgid} will be killed.\n{}",
                OVERALL_DEADLINE.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// #3024 — package-route entrypoints seed dev's wind source plan
// ---------------------------------------------------------------------------

/// Arbitrary-value utility used nowhere in the fixture except the injected
/// package page below; its hex survives into the compiled stylesheet.
const PACKAGE_ONLY_UTILITY_CLASS: &str = "bg-[#5a7b3c]";
const PACKAGE_ONLY_UTILITY_HEX: &str = "5a7b3c";

/// Install a compiled package page under a real local `node_modules` (a copy
/// of the embedded tree, as #1518's zero-pages fixture does) and inject it as
/// `/css-page` by canonical path. The wind source plan must include the
/// boot-frozen package-route entrypoint to emit its otherwise unreachable
/// class. The fixture keeps generated build files out of authored source.
fn write_package_css_preset(root: &Path) {
    let (_node_modules_handle, embedded_node_modules) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    let node_modules = root.join("node_modules");
    copy_dir(&embedded_node_modules, &node_modules).expect("copy embedded node_modules locally");

    let package_dist = node_modules.join("css-preset-pkg").join("dist");
    fs::create_dir_all(&package_dist).expect("create package dist dir");
    fs::write(
        node_modules.join("css-preset-pkg").join("package.json"),
        r#"{ "name": "css-preset-pkg", "version": "0.0.0", "type": "module" }"#,
    )
    .expect("write package manifest");
    let entrypoint = package_dist.join("css-page.js");
    fs::write(
        &entrypoint,
        format!(
            r#"import {{ jsx as _jsx }} from "@takazudo/zfb/zudo-react/jsx-runtime";
function CssPage() {{
  return _jsx("html", {{
    children: _jsx("body", {{
      children: _jsx("h1", {{
        class: "{PACKAGE_ONLY_UTILITY_CLASS}",
        children: "CONSUMER_PACKAGE_CSS_PAGE_MARKER",
      }}),
    }}),
  }});
}}
export {{ CssPage as default }};
"#
        ),
    )
    .expect("write compiled package page");

    let entrypoint_json = serde_json::to_string(
        &entrypoint
            .canonicalize()
            .expect("canonical package entrypoint")
            .to_string_lossy(),
    )
    .expect("serialize package entrypoint");
    fs::write(
        root.join("preset.mjs"),
        format!(
            r#"export default {{
  name: "consumer-preset-3024",
  setup({{ injectRoute }}) {{
    injectRoute("/css-page", {entrypoint_json});
  }},
}};
"#
        ),
    )
    .expect("write injected preset.mjs");
    fs::write(
        root.join(".gitignore"),
        ".zfb/\n.zfb-build/\n.zfb-dev-assets/\ndist/\nnode_modules/\n",
    )
    .expect("write .gitignore");
}

/// #3024 acceptance: a wind utility class used ONLY in a package-owned
/// injected route's page is emitted in dev's served `/assets/styles.css`,
/// because dev now feeds the boot-frozen survivor entrypoints into
/// `assemble_css_content_globs` exactly as `zfb build` does.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_package_route_only_utility_class_reaches_dev_css() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[package_css_e2e] node not on PATH; skipping.");
        return;
    }

    let tmp = tempfile::tempdir().expect("create tempdir for consumer fixture");
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    write_package_css_preset(&root);
    fs::write(root.join("zfb.config.json"), r##"{ "plugins": [{ "name": "./preset.mjs" }], "wind": { "tokens": { "colors": { "marker": "#123456" } } } }"##).expect("select wind for package CSS fixture");

    let stdout_path = root.join(".zfb-dev-stdout-3024.log");
    let stderr_path = root.join(".zfb-dev-stderr-3024.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    let mut session = DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path: stdout_path.clone(),
        stderr_path: stderr_path.clone(),
    };

    let body = async {
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[package_css_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready \
                     banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a parseable ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("build reqwest client");

        // The injected route must survive and render, or the CSS assertion
        // below would be meaningless (a dropped route seeds nothing).
        poll_until_contains(
            &client,
            &format!("{base}/css-page"),
            "CONSUMER_PACKAGE_CSS_PAGE_MARKER",
            ROUTE_DEADLINE,
            "injected /css-page renders",
            &session,
        )
        .await;

        poll_until_contains(
            &client,
            &format!("{base}/assets/styles.css"),
            "--zw-color-marker",
            ROUTE_DEADLINE,
            "selected wind engine emits configured marker",
            &session,
        )
        .await;

        poll_until_contains(
            &client,
            &format!("{base}/assets/styles.css"),
            PACKAGE_ONLY_UTILITY_HEX,
            ROUTE_DEADLINE,
            "package-route-only utility class reaches dev /assets/styles.css",
            &session,
        )
        .await;

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] package-route CSS dev E2E did not finish within {}s — a hang, \
                 or the package-route-only utility class never reached /assets/styles.css. \
                 Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// #3013 (#3005 repro) — plugin virtual-module-only islands discovery
// ---------------------------------------------------------------------------

/// Write a preset that registers a plugin virtual module re-exporting a
/// `"use client"` `Widget`, and injects a route whose entrypoint imports
/// `Widget` ONLY through that virtual specifier — no relative or bare
/// import reaches `Widget` any other way. Before issue #3013 wired
/// `FsResolver::with_virtual_modules` into
/// `build_default_islands_payload_with_bundle_options`, the islands scanner
/// never followed the `virtual:` edge in production/dev, so `Widget` was
/// invisible to the scanner and shipped as a dead (unhydratable) island
/// despite its rendered `data-zfb-island` marker (issue #3005).
fn write_virtual_module_islands_preset(root: &Path) {
    let preset = r#"
import path from "node:path";

export default {
  name: "consumer-preset-3013",
  setup({ projectRoot, addVirtualModule, injectRoute }) {
    const widgetPath = path.join(projectRoot, "pkg/vmodule-widget.tsx");
    addVirtualModule(
      "virtual:vmodule-only-widget",
      () => `export { Widget } from ${JSON.stringify(widgetPath)};`,
    );
    injectRoute("/vmodule-page", "./pkg/vmodule-page.tsx");
  },
};
"#;
    fs::write(root.join("preset.mjs"), preset).expect("write injected preset.mjs");

    // The "use client" island — reachable ONLY through the registered
    // virtual module below.
    let widget = r#""use client";

export function Widget() {
  return (
    <button type="button" data-vmodule-widget-marker="vmodule-widget">
      VMODULE_ONLY_WIDGET_MARKER
    </button>
  );
}
"#;
    fs::write(root.join("pkg").join("vmodule-widget.tsx"), widget)
        .expect("write pkg/vmodule-widget.tsx");

    // The injected route's entrypoint: its ONLY import of `Widget` is the
    // `virtual:vmodule-only-widget` specifier — no relative import of
    // `pkg/vmodule-widget.tsx` appears anywhere in this file.
    let vmodule_page = r#"
import { Island } from "@takazudo/zfb";
import { Widget } from "virtual:vmodule-only-widget";

export default function VmodulePage() {
  return (
    <html lang="en">
      <head><title>VModule Only Widget</title></head>
      <body>
        <h1>CONSUMER_VMODULE_PAGE_MARKER</h1>
        <Island when="load">
          <Widget />
        </Island>
      </body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("vmodule-page.tsx"), vmodule_page)
        .expect("write pkg/vmodule-page.tsx");
}

/// The core #3013/#3005 acceptance: a `"use client"` component reachable
/// ONLY through a registered plugin virtual module (no other static import)
/// must still be discovered by the islands scanner — `GET /assets/islands.js`
/// must contain the component, and the served page must stamp a matching
/// `data-zfb-island` marker (never an orphaned marker with no registry
/// entry — see `crate::commands::island_marker_check`).
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_virtual_module_only_import_reaches_islands_bundle() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[vmodule_islands_e2e] node not on PATH; skipping.");
        return;
    }

    let tmp = tempfile::tempdir().expect("create tempdir for consumer fixture");
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    write_virtual_module_islands_preset(&root);

    let (nm_handle, embedded_nm_path) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    std::os::unix::fs::symlink(&embedded_nm_path, root.join("node_modules"))
        .expect("symlink node_modules");

    let stdout_path = root.join(".zfb-dev-stdout-3013.log");
    let stderr_path = root.join(".zfb-dev-stderr-3013.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    let mut session = DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path: stdout_path.clone(),
        stderr_path: stderr_path.clone(),
    };
    // `nm_handle` must outlive the dev session.
    let _nm = nm_handle;

    let body = async {
        // Phase A: discover the port from the ready banner. A premature exit
        // with a V8/esbuild skip indicator → skip the whole test.
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[vmodule_islands_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready \
                     banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a parseable ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("build reqwest client");

        // Phase B: readiness — GET / answers 200.
        {
            let start = Instant::now();
            loop {
                if let Ok(resp) = client.get(format!("{base}/")).send().await {
                    if resp.status().as_u16() == 200 {
                        break;
                    }
                }
                assert!(
                    start.elapsed() < BOOT_DEADLINE,
                    "GET / never answered 200 within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }

        // The core #3013/#3005 acceptance, part 1: the served islands bundle
        // contains the virtual-module-only `Widget` — proof the scanner
        // followed the `virtual:` edge into `pkg/vmodule-widget.tsx`, the
        // ONLY path to `Widget` in this fixture.
        poll_until_contains(
            &client,
            &format!("{base}/assets/islands.js"),
            "VMODULE_ONLY_WIDGET_MARKER",
            ROUTE_DEADLINE,
            "virtual-module-only island reaches islands.js",
            &session,
        )
        .await;
        {
            let islands_js = client
                .get(format!("{base}/assets/islands.js"))
                .send()
                .await
                .expect("GET /assets/islands.js")
                .text()
                .await
                .unwrap_or_default();
            assert!(
                islands_js.contains("Widget"),
                "the served islands bundle must reference the `Widget` component by name.\n\
                 body:\n{islands_js}\n{}",
                session.logs(),
            );
        }

        // The core #3013/#3005 acceptance, part 2: the injected page renders
        // and stamps a `data-zfb-island` marker for the now-registered
        // `Widget` — never an orphaned marker (no registry entry).
        poll_until_contains(
            &client,
            &format!("{base}/vmodule-page"),
            "CONSUMER_VMODULE_PAGE_MARKER",
            ROUTE_DEADLINE,
            "injected /vmodule-page renders",
            &session,
        )
        .await;
        {
            let body = client
                .get(format!("{base}/vmodule-page"))
                .send()
                .await
                .expect("GET /vmodule-page")
                .text()
                .await
                .unwrap_or_default();
            assert!(
                body.contains("data-zfb-island=\"Widget\""),
                "the <Island> wrapper must stamp data-zfb-island=\"Widget\" on the rendered \
                 page — a matching registry entry for the SSR marker (#3005: previously \
                 orphaned).\nbody:\n{body}\n{}",
                session.logs(),
            );
            assert!(
                body.contains("/assets/islands.js"),
                "the served /vmodule-page HTML must reference the islands bundle.\nbody:\n\
                 {body}\n{}",
                session.logs(),
            );
        }

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] virtual-module-only islands dev E2E did not finish within {}s — a \
                 hang, or the virtual-module-only island never reached the islands bundle. \
                 Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// S4 (#1232) — dynamic injected-route render E2E
// ---------------------------------------------------------------------------

/// Write a preset that covers the three dynamic pattern families from S4:
///
/// - `/preset-docs/[slug]` — single-segment param (the primary test case).
/// - `/archive/[...rest]` — required catch-all (one or more segments).
/// - `/help/[[...section]]` — optional catch-all (zero or more segments)
///   with literal `paths()` entries, including the zero-segment case.
///   `/help` has no user `pages/` file, so the bare-prefix zero-segment
///   case is reachable through the injected fallback.
///
/// All entrypoints reflect the matched param in the body so the test can
/// assert the dynamic dispatch reached the render.
///
/// Note on the `[[...chapter]]`-vs-user-page interplay (design record §7):
/// the user's `pages/guide.tsx` owns `/guide` as a concrete URL in
/// `url_index`. If the pattern had been `/guide/[[...chapter]]`, the
/// zero-segment case (`/guide`) would have been answered by the user page
/// (it wins via `lookup_by_url` before the fallback is tried). We use
/// `/help/[[...section]]` (no user page at `/help`) to exercise the true
/// bare-prefix matching path.
fn write_dynamic_injected_preset(root: &Path) {
    let preset = r#"
export default {
  name: "consumer-preset-s4",
  setup({ injectRoute }) {
    // [slug] — primary dynamic case: /preset-docs/[slug]
    injectRoute("/preset-docs/[slug]", "./pkg/docs.tsx");
    // [...rest] — required catch-all
    injectRoute("/archive/[...rest]", "./pkg/archive.tsx");
    // [[...section]] — optional catch-all with `paths()`, bare prefix +
    // nested. (/help has no user pages/ file so the zero-segment case is
    // reachable.)
    injectRoute("/help/[[...section]]", "./pkg/help-optional.tsx");
  },
};
"#;
    fs::write(root.join("preset.mjs"), preset).expect("write dynamic preset.mjs");

    // [...rest] entrypoint.
    let archive = r#"
export default function ArchivePage() {
  return (
    <html lang="en">
      <head><title>Archive</title></head>
      <body>
        <h1>DYNAMIC_ARCHIVE_MARKER</h1>
      </body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("archive.tsx"), archive).expect("write pkg/archive.tsx");

    // [[...section]] entrypoint: optional catch-all with literal paths().
    // The slash-first requests below must match these exact path entries;
    // a trailing slash accidentally captured as part of `section` produces
    // no paths() match and therefore a real 404.
    let help_optional = r#"
export function paths() {
  return [
    { params: { section: [] }, props: { label: "root" } },
    { params: { section: ["intro"] }, props: { label: "intro" } },
    { params: { section: ["a", "b"] }, props: { label: "a-b" } },
  ];
}

export default function HelpOptional({ label }: { label: string }) {
  return (
    <html lang="en">
      <head><title>Help</title></head>
      <body>
        <h1>DYNAMIC_HELP_OPTIONAL_MARKER_{label}</h1>
      </body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("help-optional.tsx"), help_optional)
        .expect("write pkg/help-optional.tsx");
}

/// The full dynamic-injected-route render contract against a real `zfb dev`
/// (epic #1228, S4 #1232).
///
/// Boots `zfb dev` over the `package-routes-consumer` fixture with a preset
/// that injects `[slug]`, `[...rest]`, and `[[...section]]` patterns. The test
/// GETs concrete URLs that match each pattern and asserts:
///
/// - The response is 200 with the route's marker — proof Hono resolved params
///   inside V8 and the lazy adapter's synthetic entry rendered and was served.
/// - Different concrete URLs for the same pattern render correctly (slug
///   variance).
/// - The `[[...section]]` bare-prefix case (`GET /help`) matches (no user
///   `pages/help.tsx` exists, so the optional-catchall zero-segment case
///   goes through the dynamic fallback).
/// - The root page (`GET /`) is NOT hijacked by the dynamic injected
///   fallback — the user home still wins.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_dynamic_injected_route_renders() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[dynamic_injected_e2e] node not on PATH; skipping.");
        return;
    }

    let tmp = tempfile::tempdir().expect("create tempdir for consumer fixture");

    // Boot with the dynamic preset.
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    write_dynamic_injected_preset(&root);

    let (nm_handle, embedded_nm_path) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    std::os::unix::fs::symlink(&embedded_nm_path, root.join("node_modules"))
        .expect("symlink node_modules");

    let stdout_path = root.join(".zfb-dev-stdout-s4.log");
    let stderr_path = root.join(".zfb-dev-stderr-s4.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    let mut session = DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path: stdout_path.clone(),
        stderr_path: stderr_path.clone(),
    };
    // `nm_handle` must outlive the dev session.
    let _nm = nm_handle;

    let body = async {
        // Phase A: discover the port from the ready banner.
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[dynamic_injected_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("build reqwest client");

        // Phase B: readiness — GET / answers 200.
        {
            let start = Instant::now();
            loop {
                if let Ok(resp) = client.get(format!("{base}/")).send().await {
                    if resp.status().as_u16() == 200 {
                        break;
                    }
                }
                assert!(
                    start.elapsed() < BOOT_DEADLINE,
                    "GET / never answered 200 within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }

        // --- [slug] dynamic injected route: /preset-docs/[slug] ---

        // /preset-docs/getting-started: primary acceptance case.
        poll_until_contains(
            &client,
            &format!("{base}/preset-docs/getting-started"),
            "CONSUMER_PRESET_DOCS_MARKER_getting-started",
            ROUTE_DEADLINE,
            "[slug] dynamic injected /preset-docs/getting-started renders",
            &session,
        )
        .await;
        poll_until_contains(
            &client,
            &format!("{base}/preset-docs/getting-started"),
            "Consumer Demo",
            ROUTE_DEADLINE,
            "relative import bundled into the dynamic injected [slug] route",
            &session,
        )
        .await;

        // A different slug — same pattern, different concrete URL.
        poll_until_contains(
            &client,
            &format!("{base}/preset-docs/api-reference"),
            "CONSUMER_PRESET_DOCS_MARKER_api-reference",
            ROUTE_DEADLINE,
            "[slug] dynamic injected /preset-docs/api-reference renders",
            &session,
        )
        .await;

        // --- [...rest] required catch-all: /archive/[...rest] ---

        poll_until_contains(
            &client,
            &format!("{base}/archive/2024/01"),
            "DYNAMIC_ARCHIVE_MARKER",
            ROUTE_DEADLINE,
            "[...rest] dynamic injected /archive/2024/01 renders",
            &session,
        )
        .await;
        poll_until_contains(
            &client,
            &format!("{base}/archive/deep/a/b/c"),
            "DYNAMIC_ARCHIVE_MARKER",
            ROUTE_DEADLINE,
            "[...rest] dynamic injected /archive/deep/a/b/c renders",
            &session,
        )
        .await;

        // --- [[...section]] optional catch-all: /help/[[...section]] ---

        // Request the trailing-slash form first, while no canonical output
        // exists on disk. This is the #1513 reproducer: the raw `/help/`
        // fallback input does not match the optional catch-all zero-segment
        // shape, whereas canonical `/help` must reach its `paths()` entry.
        poll_until_contains(
            &client,
            &format!("{base}/help/"),
            "DYNAMIC_HELP_OPTIONAL_MARKER_root",
            ROUTE_DEADLINE,
            "[[...section]] slash-first /help/ renders (zero-segment paths() case)",
            &session,
        )
        .await;

        // Bare prefix (zero-segment case): /help. `/help` has no user pages/
        // file, so this exercises the true zero-segment fallback match.
        poll_until_contains(
            &client,
            &format!("{base}/help"),
            "DYNAMIC_HELP_OPTIONAL_MARKER_root",
            ROUTE_DEADLINE,
            "[[...section]] bare-prefix /help renders (zero-segment paths() case)",
            &session,
        )
        .await;

        // Nested path (one segment).
        poll_until_contains(
            &client,
            &format!("{base}/help/intro"),
            "DYNAMIC_HELP_OPTIONAL_MARKER_intro",
            ROUTE_DEADLINE,
            "[[...section]] nested /help/intro renders",
            &session,
        )
        .await;

        // Slash-first deeply nested (multiple segments). The trailing slash
        // must be removed before the Hono paths() lookup sees `a/b`.
        poll_until_contains(
            &client,
            &format!("{base}/help/a/b/"),
            "DYNAMIC_HELP_OPTIONAL_MARKER_a-b",
            ROUTE_DEADLINE,
            "[[...section]] slash-first nested /help/a/b/ renders",
            &session,
        )
        .await;
        poll_until_contains(
            &client,
            &format!("{base}/help/a/b"),
            "DYNAMIC_HELP_OPTIONAL_MARKER_a-b",
            ROUTE_DEADLINE,
            "[[...section]] nested /help/a/b renders",
            &session,
        )
        .await;

        // This preset has no root-scoped route. Verify its dynamic fallback
        // does not capture the fixture's user home.
        {
            let body = client
                .get(format!("{base}/"))
                .send()
                .await
                .expect("GET /")
                .text()
                .await
                .unwrap_or_default();
            assert!(
                body.contains("CONSUMER_USER_HOME_MARKER"),
                "GET / must serve the user's home page — the dynamic injected fallback must \
                 not capture root.\nbody:\n{body}\n{}",
                session.logs(),
            );
        }

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] dynamic-injected-route dev E2E did not finish within {}s — \
                 a hang, or a dynamic injected route never rendered. Process group {pgid} \
                 will be killed.\n{}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                OVERALL_DEADLINE.as_secs(),
                "check logs below",
                read_log(&stdout_path),
                read_log(&stderr_path),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// S5 (#1233) — HMR: consumer content edits refresh injected routes
// ---------------------------------------------------------------------------
//
// ## Contract being tested
//
// A content edit under a watched collection fires a watcher tick that
// rebuilds the content snapshot and swaps the route tables.  After the swap
// `note_table_swap` bumps the stale-tick generation, `mark_injected_seeds_stale`
// re-claims every STATIC injected seed's output_path, and
// `restale_dynamic_injected` re-claims every previously-rendered DYNAMIC
// injected output_path.  The NEXT request to the injected URL re-renders
// against the fresh snapshot — so the served HTML reflects the edited content
// WITHOUT a dev-server restart.
//
// This test exercises the DYNAMIC channel (#1227 item (h)): the injected
// route is `/preset-articles/[slug]` whose top-level `paths()` calls
// `content.list("articles")`. That is the supported data-loading path for
// injected routes — a STATIC injected route's own `getStaticProps` is NOT
// forwarded by the static overlay synthesizer (see `setup_hmr_fixture` and
// `commands::package_routes::synthesize_static_overlay_module`), so it could
// never read the collection in the first place.  The dynamic shape mirrors
// the real downstream zudo-doc doc routes.
//
// ## Negative (node_modules restart-only) — asserted at the unit-logic level
//
// Injected-route entrypoints live under `node_modules/@takazudo/…` which is
// deliberately absent from `DEFAULT_WATCH_ROOTS` (S5 / epic #1228 §4).
// Editing the package's own compiled source does NOT fire a watcher event
// and therefore does NOT hot-refresh the injected route — a `zfb dev`
// restart is required.  The "no event for a node_modules change" precondition
// is asserted cheaply at the unit-logic level:
//   `crates/zfb/src/commands/dev.rs::tests::default_watch_roots_excludes_node_modules`
//   `crates/zfb/src/commands/dev.rs::tests::derive_watch_roots_never_adds_node_modules`
// A live-boot negative assertion ("wait N seconds, assert NO SSE event") is
// inherently racy — a timing window too short produces false passes, a
// window too long makes the suite slow.  The unit assertion that the watcher
// root set excludes node_modules is the correct and falsifiable precondition.

/// Set up the fixture for the HMR test:
///
/// 1. Overwrite `zfb.config.json` to declare an `articles` collection under
///    `content/articles`.
/// 2. Create two initial article files.
/// 3. Write `pkg/articles-page.tsx` — a **DYNAMIC** injected page
///    (`/preset-articles/[slug]`) whose top-level `paths()` calls
///    `content.list("articles")` and returns one path per article, each
///    carrying the article's title as a prop. The default component renders
///    the per-article title.
/// 4. Write `preset.mjs` to inject `/preset-articles/[slug]` backed by it.
///
/// ## Why a DYNAMIC route with `paths()` (not a static `getStaticProps`)
///
/// The static overlay synthesizer
/// (`commands::package_routes::synthesize_static_overlay_module`) emits only
/// `export { default } from <spec>` plus the inlined prerender — it does NOT
/// forward a package page's own `getStaticProps`. So a STATIC injected route
/// whose page reads a collection via `getStaticProps` never receives its
/// props (the `articles` prop is `undefined`) — identical behaviour in
/// `zfb build` and dev (correct parity, not a dev bug). The supported
/// data-loading channel for injected routes is a **dynamic** route's
/// top-level `paths()`, which the dynamic overlay synthesizer
/// (`synthesize_dynamic_overlay_module`) DOES surface. This mirrors the real
/// downstream shape (zudo-doc's `[[...slug]]` doc routes whose `paths()`
/// list the collection) and matches the build-side coverage in
/// `build_package_routes.rs::dynamic_package_route_runtime_content_list_paths_enumerates`.
///
/// Returns the path to the article used as the HMR edit target.
fn setup_hmr_fixture(root: &Path) -> PathBuf {
    // 1. Patch the config to declare the collection.
    let config_json = r#"
{
  "plugins": [{ "name": "./preset.mjs" }],
  "collections": [
    { "name": "articles", "path": "content/articles" }
  ]
}
"#;
    fs::write(root.join("zfb.config.json"), config_json.trim_start())
        .expect("write zfb.config.json with articles collection");

    // 2. Create the collection directory + two initial articles.
    let articles_dir = root.join("content").join("articles");
    fs::create_dir_all(&articles_dir).expect("create content/articles");
    fs::write(
        articles_dir.join("intro.md"),
        "---\ntitle: Introduction\n---\n\nIntro body.\n",
    )
    .expect("write intro.md");
    let edit_target = articles_dir.join("feature.md");
    fs::write(
        &edit_target,
        "---\ntitle: V1-HMR-ARTICLE-TITLE\n---\n\nFeature body.\n",
    )
    .expect("write feature.md");

    // 3. Write the dynamic injected page. `paths()` reads the collection at
    //    request time (runtime `content.list` — non-literal, so it is
    //    enumerated via the V8 `__paths__` worker each tick against the fresh
    //    content view) and returns one path per article carrying its title prop.
    let articles_page = r#"
import type { PathsContext } from "@takazudo/zfb/content";

export async function paths({ content }: PathsContext) {
  const articles = await content.list<"articles", { title: string }>("articles");
  return articles.map((a) => ({
    params: { slug: a.id },
    props: { slug: a.id, title: a.data.title },
  }));
}

type Props = { slug: string; title: string };

export default function ArticlePage({ slug, title }: Props) {
  return (
    <html lang="en">
      <head><title>{title}</title></head>
      <body>
        <h1>INJECTED_ARTICLES_MARKER</h1>
        <p data-slug={slug}>{title}</p>
      </body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("articles-page.tsx"), articles_page)
        .expect("write pkg/articles-page.tsx");

    // 4. Write the preset that injects the DYNAMIC /preset-articles/[slug].
    let preset = r#"
export default {
  name: "consumer-preset-s5-hmr",
  setup({ injectRoute }) {
    // Dynamic injected route whose paths() reads the `articles` collection.
    // A content edit under content/articles live-refreshes the already-
    // rendered concrete URL via the per-tick snapshot rebuild + the per-swap
    // re-stale of previously-rendered dynamic injected outputs (S5 / #1233,
    // #1227 item (h)).
    injectRoute("/preset-articles/[slug]", "./pkg/articles-page.tsx");
  },
};
"#;
    fs::write(root.join("preset.mjs"), preset).expect("write HMR preset.mjs");

    edit_target
}

/// Subscribe to the dev server's SSE live-reload endpoint.
/// Must be called BEFORE the edit whose tick it is meant to observe.
async fn subscribe_sse(base: &str) -> reqwest::Response {
    let resp = zfb_test_utils::open_sse(base).await;
    assert_eq!(resp.status().as_u16(), 200, "SSE endpoint must answer 200");
    resp
}

/// S5 HMR contract: editing a watched collection file (content/articles/…)
/// causes a DYNAMIC injected route (`/preset-articles/[slug]`) whose
/// `paths()` reads that collection via `content.list(…)` to re-render and
/// serve the updated content at the same concrete URL — without a `zfb dev`
/// restart (#1227 item (h)).
///
/// ## Test level
///
/// Level 4 — real `zfb dev` process, real watcher, real V8 render,
/// real HTTP response.  Required because the HMR seam spans the watcher
/// tick, the content snapshot, the V8 bundle, and the lazy renderer; a
/// lower level cannot cover this end-to-end path.
///
/// ## Negative (node_modules restart-only)
///
/// The node_modules watch-exclusion contract is asserted at the unit-logic
/// level — see the module-level comment above and the two unit tests in
/// `crates/zfb/src/commands/dev.rs::tests`.  This test focuses on the
/// positive path only.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_injected_route_hmr_content_edit_refreshes() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[hmr_injected_e2e] node not on PATH; skipping.");
        return;
    }

    let tmp = tempfile::tempdir().expect("create tempdir for HMR fixture");
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");

    // Set up the HMR-specific fixture contents (collection + injected page).
    let edit_target = setup_hmr_fixture(&root);

    // Symlink node_modules (same discipline as S3/S4 tests).
    let (nm_handle, embedded_nm_path) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    std::os::unix::fs::symlink(&embedded_nm_path, root.join("node_modules"))
        .expect("symlink node_modules");

    let stdout_path = root.join(".zfb-dev-stdout-s5.log");
    let stderr_path = root.join(".zfb-dev-stderr-s5.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    let mut session = DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path: stdout_path.clone(),
        stderr_path: stderr_path.clone(),
    };
    // Keep the node_modules TempDir alive for the whole test.
    let _nm = nm_handle;

    let body = async {
        // ── Phase A: port discovery ──────────────────────────────────────
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[hmr_injected_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .expect("build reqwest client");

        // ── Phase B: HTTP readiness ───────────────────────────────────────
        {
            let start = Instant::now();
            loop {
                if let Ok(resp) = client.get(format!("{base}/")).send().await {
                    if resp.status().as_u16() == 200 {
                        break;
                    }
                }
                assert!(
                    start.elapsed() < BOOT_DEADLINE,
                    "GET / never answered 200 within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }

        // ── Phase C: watcher-live handshake ───────────────────────────────
        //
        // Subscribe to SSE FIRST, then write fresh-named warmup content files
        // under `content/articles/` (the watched collection root) until the
        // first SSE event arrives — proving the watch stream is past its
        // startup dead window. Mirrors the dev_serve_e2e.rs handshake pattern.
        //
        // Warmup slugs (`__warmup-N`) never collide with the asserted article.
        {
            let sse = subscribe_sse(&base).await;
            let stop = Arc::new(AtomicBool::new(false));
            let articles_dir = root.join("content").join("articles");
            let writer = {
                let articles_dir = articles_dir.clone();
                let stop = Arc::clone(&stop);
                tokio::spawn(async move {
                    let mut i = 0u32;
                    while !stop.load(Ordering::SeqCst) {
                        let warmup = articles_dir.join(format!("__warmup-{i}.md"));
                        let _ = fs::write(
                            &warmup,
                            format!("---\ntitle: warmup {i}\n---\n\nwarmup body.\n"),
                        );
                        i += 1;
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                })
            };
            let first = next_sse_event_name(sse, SSE_DEADLINE)
                .await
                .expect("read SSE stream during watcher-live handshake");
            stop.store(true, Ordering::SeqCst);
            let _ = writer.await;
            assert!(
                first.is_some(),
                "watcher never became live: no warmup-induced SSE event within {}s \
                 (watcher stream failed to start or lazy-stale gate regressed).\n{}",
                SSE_DEADLINE.as_secs(),
                session.logs(),
            );
        }

        // ── Phase D: baseline — /preset-articles/feature serves V1 title ──
        //
        // Confirm the dynamic injected route renders the edit-target article's
        // concrete URL before the HMR edit. `feature.md` → slug `feature`.
        // This first request is what writes the dynamic injected output file to
        // disk (request-time synthetic-entry path, S4) — the route Part B must
        // re-stale on the content-edit tick.
        poll_until_contains(
            &client,
            &format!("{base}/preset-articles/feature"),
            "INJECTED_ARTICLES_MARKER",
            ROUTE_DEADLINE,
            "HMR baseline: /preset-articles/feature serves the injected marker",
            &session,
        )
        .await;
        poll_until_contains(
            &client,
            &format!("{base}/preset-articles/feature"),
            "V1-HMR-ARTICLE-TITLE",
            ROUTE_DEADLINE,
            "HMR baseline: /preset-articles/feature renders the V1 article title",
            &session,
        )
        .await;

        // ── Phase E: HMR positive — content edit refreshes injected route ─
        //
        // The mechanism (S3 / S5, epic #1228 §4; #1227 item (h)):
        //   edit → watcher tick → assemble_and_bundle_dev rebuilds the content
        //   snapshot → new bundle bytes → Phase-B skip fails → full
        //   refresh_bundle_and_routes runs → note_table_swap bumps the
        //   generation → mark_injected_seeds_stale re-stales STATIC seeds AND
        //   restale_dynamic_injected re-stales every previously-rendered
        //   DYNAMIC injected output (the `feature` URL's file)
        //   → the next GET re-renders with the fresh snapshot and serves the
        //   new title.
        //
        // The SSE `page` event proves a full tick fired (not just a file
        // create/warmup aliasing the signal — the V2 marker asserts the edit
        // actually reached the renderer).
        {
            let sse = subscribe_sse(&base).await;
            fs::write(
                &edit_target,
                "---\ntitle: V2-HMR-ARTICLE-TITLE\n---\n\nFeature body updated.\n",
            )
            .expect("write V2 article title");

            // Wait for the SSE `page` event that signals the tick completed.
            let ev = next_sse_event_name(sse, SSE_DEADLINE)
                .await
                .expect("read SSE stream after content edit");
            assert_eq!(
                ev.as_deref(),
                Some("page"),
                "a content edit in a watched collection must broadcast an SSE `page` \
                 event — the HMR tick did not fire or the stale-gate regressed.\n{}",
                session.logs(),
            );

            // The authoritative assertion: the dynamic injected route now
            // serves the V2 title at the SAME concrete URL.  Polled (not
            // single-shot) because the lazy renderer writes on the first
            // request AFTER the tick's re-stale of the dynamic injected output.
            poll_until_contains(
                &client,
                &format!("{base}/preset-articles/feature"),
                "V2-HMR-ARTICLE-TITLE",
                ROUTE_DEADLINE,
                "HMR positive: /preset-articles/feature must serve the V2 title after content edit",
                &session,
            )
            .await;

            // Belt-and-suspenders: the V1 title must be gone.
            let body = client
                .get(format!("{base}/preset-articles/feature"))
                .send()
                .await
                .expect("GET /preset-articles/feature after HMR edit")
                .text()
                .await
                .unwrap_or_default();
            assert!(
                !body.contains("V1-HMR-ARTICLE-TITLE"),
                "V1 article title must NOT appear after the HMR edit; \
                 the dynamic injected route is serving stale content.\nbody:\n{body}\n{}",
                session.logs(),
            );
        }

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] HMR injected-route E2E did not finish within {}s — \
                 a hang, or the injected route never reflected the content edit. \
                 Process group {pgid} will be killed.\n{}",
                OVERALL_DEADLINE.as_secs(),
                session.logs(),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// S6 (#1234) — CONFIRM gate: trailing-slash parity
// ---------------------------------------------------------------------------
//
// ## Contract being tested
//
// The render-on-request hook receives a **prefix-stripped, query-stripped**
// path (`render_hook.rs:99-104`). `lookup_by_url` normalizes trailing slash,
// `index.html` duality, and percent-encoding before consulting `url_index`, so
// static `/preset-about` and `/preset-about/` resolve to one output. Dynamic
// injected routes have no boot-time `url_index` entry: `pattern_matches` keeps
// Hono's raw grammar and intentionally does NOT normalize them. Since #1513,
// the lazy-render adapter percent-decodes and trims trailing slashes before
// dynamic matching, dispatch, and output-path derivation. This is internal
// canonicalization only; neither route is redirected.
//
// ## Why a separate test
//
// S3/S4 focus on *presence* of the marker; they don't exercise the trailing-
// slash variant.  Adding trailing-slash assertions there would interleave
// concerns into already long test bodies.  A dedicated test with a clear name
// is easier for the manager to identify and run during the confirm gate.

/// Write a preset that injects both a static and a dynamic route, with no
/// user-page collision, for trailing-slash parity checks only.
fn write_trailing_slash_preset(root: &Path) {
    let preset = r#"
export default {
  name: "consumer-preset-s6-trailing-slash",
  setup({ injectRoute }) {
    // Static: /preset-about (URL == pattern, seeded into url_index at boot).
    injectRoute("/preset-about", "./pkg/about.tsx");
    // Dynamic: /preset-docs/[slug] (request-time synthetic entry).
    injectRoute("/preset-docs/[slug]", "./pkg/docs.tsx");
  },
};
"#;
    fs::write(root.join("preset.mjs"), preset).expect("write trailing-slash preset.mjs");
}

/// S6 CONFIRM gate: trailing-slash parity for both static and dynamic
/// injected routes under a real `zfb dev` (epic #1228, S6 #1234).
///
/// Asserts that a trailing slash is transparent, with the trailing-slash form
/// requested first so no pre-existing disk artifact can mask the fallback:
///
/// - `GET /preset-about` and `GET /preset-about/` both return 200 with
///   `CONSUMER_PRESET_ABOUT_MARKER` — the static injected route is served
///   from the same `html_root/preset-about/index.html` for both URL forms.
/// - `GET /preset-docs/getting-started` and
///   `GET /preset-docs/getting-started/` both return 200 with the docs
///   marker — the dynamic injected route is canonicalized before its first
///   render, then the slashless form serves the same output.
///
/// ## Test level
///
/// Level 4 — real `zfb dev` process, real HTTP requests. Required because
/// trailing-slash normalization spans HTTP dispatch, the lazy injected-route
/// adapter, and the V8 `paths()` lookup in a way no lower level can exercise
/// end-to-end.
#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_trailing_slash_parity() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[trailing_slash_e2e] node not on PATH; skipping.");
        return;
    }

    let tmp = tempfile::tempdir().expect("create tempdir for trailing-slash fixture");
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    write_trailing_slash_preset(&root);

    let (nm_handle, embedded_nm_path) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    std::os::unix::fs::symlink(&embedded_nm_path, root.join("node_modules"))
        .expect("symlink node_modules");

    let stdout_path = root.join(".zfb-dev-stdout-s6.log");
    let stderr_path = root.join(".zfb-dev-stderr-s6.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    let mut session = DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path: stdout_path.clone(),
        stderr_path: stderr_path.clone(),
    };
    // Keep the node_modules TempDir alive for the whole test.
    let _nm = nm_handle;

    let body = async {
        // Phase A: discover the port from the ready banner.
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[trailing_slash_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready banner.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            // Do NOT follow redirects: a trailing-slash redirect (301/308)
            // instead of a 200 would indicate the dev server is not serving
            // the file at the trailing-slash URL directly, which is a
            // regression in `lookup_by_url` normalization.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build reqwest client");

        // Phase B: readiness — GET / answers 200.
        {
            // Use a separate client that follows redirects for the readiness
            // check (the root URL itself may redirect or be served directly).
            let ready_client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .build()
                .expect("build ready client");
            let start = Instant::now();
            loop {
                if let Ok(resp) = ready_client.get(format!("{base}/")).send().await {
                    if resp.status().as_u16() == 200 {
                        break;
                    }
                }
                assert!(
                    start.elapsed() < BOOT_DEADLINE,
                    "GET / never answered 200 within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }

        // --- Trailing-slash parity: STATIC injected route ---

        // With trailing slash FIRST — must render directly, not redirect.
        // `lookup_by_url` normalizes trailing slash before consulting
        // `url_index` (`dev.rs:2703-2722`), so this must be a 200 with
        // the same content, not a 301/308.  The no-redirect `client` makes
        // a 3xx status bypass the `status == 200` guard below and fall
        // through to an explicit redirect-regression panic.
        poll_until_200_not_redirect(
            &client,
            &format!("{base}/preset-about/"),
            "CONSUMER_PRESET_ABOUT_MARKER",
            ROUTE_DEADLINE,
            "static injected /preset-about/ (trailing slash)",
            &session,
        )
        .await;

        // Without trailing slash (canonical form) serves the same output.
        poll_until_contains(
            &client,
            &format!("{base}/preset-about"),
            "CONSUMER_PRESET_ABOUT_MARKER",
            ROUTE_DEADLINE,
            "static injected /preset-about (no trailing slash) renders",
            &session,
        )
        .await;

        // --- Trailing-slash parity: DYNAMIC injected route ---

        // With trailing slash FIRST — #1513 canonicalizes the fallback URL
        // before Hono's paths() lookup, so this creates the canonical output
        // instead of falling through to a 404.
        poll_until_200_not_redirect(
            &client,
            &format!("{base}/preset-docs/getting-started/"),
            "CONSUMER_PRESET_DOCS_MARKER_getting-started",
            ROUTE_DEADLINE,
            "dynamic injected /preset-docs/getting-started/ (trailing slash)",
            &session,
        )
        .await;

        // Without trailing slash serves the output created by the same
        // canonical dynamic entry.
        poll_until_contains(
            &client,
            &format!("{base}/preset-docs/getting-started"),
            "CONSUMER_PRESET_DOCS_MARKER_getting-started",
            ROUTE_DEADLINE,
            "dynamic injected /preset-docs/getting-started (no trailing slash) renders",
            &session,
        )
        .await;

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] trailing-slash parity dev E2E did not finish within {}s — \
                 a hang, or an injected route did not serve identical content for its \
                 trailing-slash variant. Process group {pgid} will be killed.\n{}\n\
                 --- stdout ---\n{}\n--- stderr ---\n{}",
                OVERALL_DEADLINE.as_secs(),
                "check logs below",
                read_log(&stdout_path),
                read_log(&stderr_path),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// #1515 - injected root routes obey the same dev precedence as build
// ---------------------------------------------------------------------------

/// Write a preset that injects the site root `/` and a sibling static route.
///
/// The host accepts root registration in both modes. Route selection then
/// follows the normal user-page precedence: a real `pages/index` shadows the
/// injected root, while an unclaimed root renders the package entrypoint.
fn write_root_injecting_preset(root: &Path) {
    let preset = r#"
export default {
  name: "consumer-preset-root-inject",
  setup({ injectRoute }) {
    // Root registration is accepted in dev and build. A user pages/index
    // shadows it when present.
    injectRoute("/", "./pkg/root-shadow.tsx");
    // A sibling route verifies the rest of setup still renders normally.
    injectRoute("/preset-about", "./pkg/about.tsx");
  },
};
"#;
    fs::write(root.join("preset.mjs"), preset).expect("write root-injecting preset.mjs");

    let root_shadow = r#"
export default function RootShadow() {
  return (
    <html lang="en">
      <head><title>Injected Root</title></head>
      <body><h1>INJECTED_ROOT_SHADOW_MARKER</h1></body>
    </html>
  );
}
"#;
    fs::write(root.join("pkg").join("root-shadow.tsx"), root_shadow)
        .expect("write pkg/root-shadow.tsx");
}

/// Exercise the two root-precedence cases against a real `zfb dev` process.
/// The no-user-index case proves the injected root stages and renders; the
/// user-index case proves the existing shape-key precedence remains intact.
async fn run_root_injecting_dev_case(with_user_index: bool) {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[injected_root_e2e] node not on PATH; skipping.");
        return;
    }

    let scenario = if with_user_index {
        "user pages/index shadows injected root"
    } else {
        "injected root renders without user pages/index"
    };
    let tmp = tempfile::tempdir().expect("create tempdir for consumer fixture");
    let root = tmp
        .path()
        .canonicalize()
        .expect("canonicalize fixture root");
    copy_dir(&fixture_dir(), &root).expect("copy fixture into tempdir");
    if !with_user_index {
        fs::remove_file(root.join("pages").join("index.tsx"))
            .expect("remove fixture pages/index.tsx");
    }
    write_root_injecting_preset(&root);

    let (nm_handle, embedded_nm_path) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    std::os::unix::fs::symlink(&embedded_nm_path, root.join("node_modules"))
        .expect("symlink node_modules");

    let stdout_path = root.join(".zfb-dev-root-stdout.log");
    let stderr_path = root.join(".zfb-dev-root-stderr.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(&root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    let mut session = DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path: stdout_path.clone(),
        stderr_path: stderr_path.clone(),
    };
    // `nm_handle` must outlive the dev session.
    let _nm = nm_handle;

    let body = async {
        // Phase A: a root registration must not crash plugin setup before the
        // ready banner is emitted.
        let boot_start = Instant::now();
        let port = loop {
            if let Some(status) = session.guard.try_exit_status() {
                let combined = format!(
                    "{}{}",
                    read_log(&session.stdout_path),
                    read_log(&session.stderr_path)
                );
                if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                    eprintln!(
                        "[injected_root_e2e] `zfb dev` exited with a known-skip indicator; \
                         skipping.\n{}",
                        session.logs(),
                    );
                    return Outcome::Skipped;
                }
                panic!(
                    "`zfb dev` exited prematurely (status {status:?}) before the ready banner \
                     for {scenario}.\n{}",
                    session.logs(),
                );
            }
            if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                break port;
            }
            assert!(
                boot_start.elapsed() < BOOT_DEADLINE,
                "`zfb dev` did not print a ready banner within {}s.\n{}",
                BOOT_DEADLINE.as_secs(),
                session.logs(),
            );
            tokio::time::sleep(POLL_INTERVAL).await;
        };
        let base = format!("http://localhost:{port}");
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("build reqwest client");

        // Phase B: readiness - GET / answers 200 in both precedence cases.
        {
            let start = Instant::now();
            loop {
                if let Ok(resp) = client.get(format!("{base}/")).send().await {
                    if resp.status().as_u16() == 200 {
                        break;
                    }
                }
                assert!(
                    start.elapsed() < BOOT_DEADLINE,
                    "GET / never answered 200 within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }

        let (expected_marker, forbidden_marker, root_phase) = if with_user_index {
            (
                "CONSUMER_USER_HOME_MARKER",
                "INJECTED_ROOT_SHADOW_MARKER",
                "user pages/index wins over injected root",
            )
        } else {
            (
                "INJECTED_ROOT_SHADOW_MARKER",
                "CONSUMER_USER_HOME_MARKER",
                "injected root renders without user pages/index",
            )
        };
        poll_until_contains(
            &client,
            &format!("{base}/"),
            expected_marker,
            ROUTE_DEADLINE,
            root_phase,
            &session,
        )
        .await;
        let root_body = client
            .get(format!("{base}/"))
            .send()
            .await
            .expect("GET /")
            .text()
            .await
            .unwrap_or_default();
        assert!(
            !root_body.contains(forbidden_marker),
            "GET / unexpectedly rendered {forbidden_marker:?} for {scenario}.\nbody:\n{root_body}\n{}",
            session.logs(),
        );

        poll_until_contains(
            &client,
            &format!("{base}/preset-about"),
            "CONSUMER_PRESET_ABOUT_MARKER",
            ROUTE_DEADLINE,
            "sibling injected /preset-about renders after root registration",
            &session,
        )
        .await;

        Outcome::Completed
    };

    let outcome = tokio::time::timeout(OVERALL_DEADLINE, body).await;
    match outcome {
        Ok(Outcome::Completed) | Ok(Outcome::Skipped) => {}
        Err(_) => {
            panic!(
                "[watchdog] injected-root dev E2E ({scenario}) did not finish within {}s. \
                 Process group {pgid} will be killed.\n--- stdout ---\n{}\n--- stderr ---\n{}",
                OVERALL_DEADLINE.as_secs(),
                read_log(&stdout_path),
                read_log(&stderr_path),
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_injected_root_renders_without_user_index() {
    run_root_injecting_dev_case(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dev_e2e_user_root_wins_over_injected_root() {
    run_root_injecting_dev_case(true).await;
}

// ---------------------------------------------------------------------------
// #1518 - composed confirmation for zudolab/zudo-doc's true zero-pages goal
// ---------------------------------------------------------------------------

/// Create one fresh consumer root with no `pages/` directory. Its two
/// entrypoints are tsup-style compiled ESM files installed in a real local
/// pnpm-shaped `node_modules` store, rather than in the external directory
/// symlink used by the older consumer fixture harness.
fn write_zero_pages_consumer_fixture(root: &Path) {
    fs::create_dir_all(root).expect("create zero-pages consumer root");
    assert!(
        !root.join("pages").exists(),
        "the zero-pages consumer fixture must never create a pages directory"
    );

    let (_node_modules_handle, embedded_node_modules) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    let node_modules = root.join("node_modules");
    copy_dir(&embedded_node_modules, &node_modules).expect("copy embedded node_modules locally");
    let node_modules_metadata = fs::symlink_metadata(&node_modules).expect("node_modules metadata");
    assert!(
        node_modules_metadata.file_type().is_dir() && !node_modules_metadata.file_type().is_symlink(),
        "the zero-pages consumer must use a real local node_modules directory, not an external whole-directory symlink"
    );

    // This is the package's real canonical path under pnpm, not merely its
    // consumer-facing `node_modules/@takazudo/zudo-doc` symlink.
    let package_root = node_modules
        .join(".pnpm")
        .join("@takazudo+zudo-doc@0.0.0")
        .join("node_modules")
        .join("@takazudo")
        .join("zudo-doc");
    let routes_dir = package_root.join("dist/routes");
    fs::create_dir_all(&routes_dir).expect("create pnpm package routes directory");
    fs::write(
        package_root.join("package.json"),
        r#"{ "name": "@takazudo/zudo-doc", "version": "0.0.0", "type": "module" }"#,
    )
    .expect("write pnpm package manifest");

    let root_entrypoint = routes_dir.join("index.js");
    fs::write(
        &root_entrypoint,
        r#"import { jsx as _jsx } from "@takazudo/zfb/zudo-react/jsx-runtime";
function IndexPage() {
  return _jsx("html", {
    children: _jsx("body", {
      children: _jsx("p", { children: "ZERO_PAGES_ROOT_MARKER" }),
    }),
  });
}
export { IndexPage as default };
"#,
    )
    .expect("write compiled root entrypoint");

    let docs_entrypoint = routes_dir.join("docs-slug.js");
    fs::write(
        &docs_entrypoint,
        r#"import { jsx as _jsx } from "@takazudo/zfb/zudo-react/jsx-runtime";
import { docSlugs } from "virtual:zudo-doc-route-slugs";
function paths() {
  return docSlugs.map((slug) => ({
    params: { slug: slug.split("/") },
    props: { slug },
  }));
}
function DocsPage({ slug }) {
  return _jsx("html", {
    children: _jsx("body", {
      children: _jsx("p", { children: "ZERO_PAGES_DOCS_MARKER_" + slug }),
    }),
  });
}
export { DocsPage as default, paths };
"#,
    )
    .expect("write compiled dynamic entrypoint");

    let package_link = node_modules.join("@takazudo/zudo-doc");
    fs::create_dir_all(package_link.parent().expect("scoped package parent"))
        .expect("create scoped package parent");
    std::os::unix::fs::symlink(&package_root, &package_link).expect("create pnpm package link");

    let canonical_node_modules = node_modules.canonicalize().expect("canonical node_modules");
    let canonical_root_entrypoint = root_entrypoint
        .canonicalize()
        .expect("canonical root entrypoint");
    let canonical_docs_entrypoint = docs_entrypoint
        .canonicalize()
        .expect("canonical docs entrypoint");
    for (route_name, entrypoint) in [
        ("root", &canonical_root_entrypoint),
        ("docs", &canonical_docs_entrypoint),
    ] {
        assert!(
            entrypoint.starts_with(&canonical_node_modules),
            "the injected {route_name} entrypoint must canonically remain under the consumer's real node_modules: {}",
            entrypoint.display()
        );
    }
    let pnpm_package_suffix = Path::new(".pnpm")
        .join("@takazudo+zudo-doc@0.0.0")
        .join("node_modules")
        .join("@takazudo")
        .join("zudo-doc")
        .join("dist/routes");
    assert!(
        canonical_root_entrypoint.ends_with(pnpm_package_suffix.join("index.js")),
        "the root entrypoint must use the pnpm store layout: {}",
        canonical_root_entrypoint.display()
    );
    assert!(
        canonical_docs_entrypoint.ends_with(pnpm_package_suffix.join("docs-slug.js")),
        "the docs entrypoint must use the pnpm store layout: {}",
        canonical_docs_entrypoint.display()
    );
    assert_eq!(
        package_link
            .canonicalize()
            .expect("canonical pnpm package link"),
        package_root
            .canonicalize()
            .expect("canonical pnpm package root"),
        "the consumer-facing package link must resolve to the pnpm store directory"
    );

    let root_entrypoint_json = serde_json::to_string(&canonical_root_entrypoint.to_string_lossy())
        .expect("serialize root entrypoint");
    let docs_entrypoint_json = serde_json::to_string(&canonical_docs_entrypoint.to_string_lossy())
        .expect("serialize docs entrypoint");
    fs::write(
        root.join("preset.mjs"),
        format!(
            r#"export default {{
  name: "zero-pages-zudo-doc-certification",
  setup({{ injectRoute, addVirtualModule }}) {{
    addVirtualModule(
      "virtual:zudo-doc-route-slugs",
      () => "export const docSlugs = ['getting-started'];",
    );
    injectRoute("/", {root_entrypoint_json});
    injectRoute("/docs/[[...slug]]", {docs_entrypoint_json});
  }},
}};
"#
        ),
    )
    .expect("write zero-pages preset");
    fs::write(
        root.join("zfb.config.json"),
        r#"{ "plugins": [{ "name": "./preset.mjs" }] }
"#,
    )
    .expect("write zero-pages config");
    assert!(
        !root.join("pages").exists(),
        "the prepared zero-pages consumer fixture must have no pages directory"
    );
    assert!(
        !root.join("routes-src").exists() && !root.join(".zudo-doc").exists(),
        "the certification fixture must not rely on zudo-doc's routes-src or staging workarounds"
    );
}

/// Spawn the prepared #1518 fixture with the same process-group discipline as
/// the other real-dev tests in this binary. `CrossBinaryE2eLock` is acquired by
/// the caller before this process starts.
fn spawn_zero_pages_dev(root: &Path) -> DevSession {
    let stdout_path = root.join(".zfb-dev-zero-pages-stdout.log");
    let stderr_path = root.join(".zfb-dev-zero-pages-stderr.log");
    let stdout_file = fs::File::create(&stdout_path).expect("create zero-pages stdout log");
    let stderr_file = fs::File::create(&stderr_path).expect("create zero-pages stderr log");

    let mut cmd = Command::new(zfb_binary!());
    cmd.arg("dev")
        .arg("--port")
        .arg("0")
        .current_dir(root)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    cmd.env_remove("ZFB_DEV_EAGER")
        .env_remove("ZFB_LAZY_DEV_RENDER")
        .env_remove("ZFB_DEV_DEFER_BUNDLE")
        .env_remove("ZFB_DEV_TEST_SLOW_BOOT_RENDER_MS");
    cmd.process_group(0);

    let child = cmd.spawn().expect("spawn zero-pages `zfb dev`");
    let pgid = child.id() as libc::pid_t;
    DevSession {
        guard: DevServerGuard { child, pgid },
        stdout_path,
        stderr_path,
    }
}

/// Run the build half of the confirmation. A missing local V8/esbuild setup
/// follows the existing binary's explicit skip convention; every other build
/// failure is a test failure with captured output.
fn run_zero_pages_build(root: &Path) -> bool {
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .expect("run zero-pages `zfb build`");
    if output.status.success() {
        return true;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}");
    if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
        eprintln!(
            "[zero_pages_e2e] `zfb build` exited with a known-skip indicator; skipping.\n{combined}"
        );
        return false;
    }
    panic!(
        "zero-pages `zfb build` failed with {}.\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        output.status
    );
}

/// zudolab/zudo-doc #2670 confirmation: a consumer with genuinely zero user
/// pages can own `/` and `/docs/[[...slug]]` entirely through compiled package
/// routes under real local node_modules. This proves both the package's
/// `routes-src` and `.zudo-doc` staging workarounds can be removed together.
///
/// Level 4: a real `zfb dev` process exercises lazy route dispatch, V8 path
/// evaluation, virtual-module resolution, and HTTP serving; a separate real
/// `zfb build` process verifies the emitted output. The existing test binary
/// is already serialized by the `e2e-heavy` nextest group and its flock. This
/// remains CI-capable coverage, not an ignored or quarantined verification.
#[tokio::test(flavor = "multi_thread")]
async fn dev_and_build_e2e_confirm_zero_pages_compiled_node_modules_routes() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[zero_pages_e2e] node not on PATH; skipping.");
        return;
    }

    // Materialize twice, rather than reusing a root after dev has lazily
    // written HTML. The build assertions therefore cannot be satisfied by
    // output created during the slash-first dev request.
    let dev_tmp = tempfile::tempdir().expect("create zero-pages dev tempdir");
    let dev_root = dev_tmp.path().join("zero-pages-consumer");
    write_zero_pages_consumer_fixture(&dev_root);
    let build_tmp = tempfile::tempdir().expect("create zero-pages build tempdir");
    let build_root = build_tmp.path().join("zero-pages-consumer");
    write_zero_pages_consumer_fixture(&build_root);
    assert_ne!(
        dev_root.canonicalize().expect("canonical dev root"),
        build_root.canonicalize().expect("canonical build root"),
        "dev and build must use separate fresh consumer fixture copies"
    );

    let dev_completed = {
        let mut session = spawn_zero_pages_dev(&dev_root);
        let pgid = session.guard.pgid;
        let stdout_path = session.stdout_path.clone();
        let stderr_path = session.stderr_path.clone();
        let body = async {
            // The ready banner is intentionally the only readiness signal
            // before the first HTTP request. The first route request below is
            // `/docs/getting-started/`, so a prior disk write cannot mask a
            // dynamic trailing-slash fallback failure.
            let boot_start = Instant::now();
            let port = loop {
                if let Some(status) = session.guard.try_exit_status() {
                    let combined = format!(
                        "{}{}",
                        read_log(&session.stdout_path),
                        read_log(&session.stderr_path)
                    );
                    if combined.contains("direct-v8 = off") || combined.contains("no esbuild") {
                        eprintln!(
                            "[zero_pages_e2e] `zfb dev` exited with a known-skip indicator; \
                             skipping.\n{}",
                            session.logs(),
                        );
                        return Outcome::Skipped;
                    }
                    panic!(
                        "zero-pages `zfb dev` exited prematurely (status {status:?}) before \
                         the ready banner.\n{}",
                        session.logs(),
                    );
                }
                if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                    break port;
                }
                assert!(
                    boot_start.elapsed() < BOOT_DEADLINE,
                    "zero-pages `zfb dev` did not print a ready banner within {}s.\n{}",
                    BOOT_DEADLINE.as_secs(),
                    session.logs(),
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            };
            let base = format!("http://localhost:{port}");
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("build zero-pages reqwest client");

            // First HTTP request: the trailing-slash dynamic route has no
            // canonical output on disk yet. It must render directly with no
            // redirect, proving #1513's canonicalization reaches the nonliteral
            // compiled `paths()` function and its virtual-module input.
            poll_until_200_not_redirect(
                &client,
                &format!("{base}/docs/getting-started/"),
                "ZERO_PAGES_DOCS_MARKER_getting-started",
                ROUTE_DEADLINE,
                "zero-pages slash-first /docs/getting-started/ renders",
                &session,
            )
            .await;
            poll_until_contains(
                &client,
                &format!("{base}/docs/getting-started"),
                "ZERO_PAGES_DOCS_MARKER_getting-started",
                ROUTE_DEADLINE,
                "zero-pages /docs/getting-started renders",
                &session,
            )
            .await;
            poll_until_contains(
                &client,
                &format!("{base}/"),
                "ZERO_PAGES_ROOT_MARKER",
                ROUTE_DEADLINE,
                "zero-pages injected root renders",
                &session,
            )
            .await;

            Outcome::Completed
        };

        match tokio::time::timeout(OVERALL_DEADLINE, body).await {
            Ok(Outcome::Completed) => true,
            Ok(Outcome::Skipped) => false,
            Err(_) => {
                panic!(
                    "[watchdog] zero-pages dev E2E did not finish within {}s. Process group \
                     {pgid} will be killed.\n--- stdout ---\n{}\n--- stderr ---\n{}",
                    OVERALL_DEADLINE.as_secs(),
                    read_log(&stdout_path),
                    read_log(&stderr_path),
                );
            }
        }
    };
    if !dev_completed {
        return;
    }

    if !run_zero_pages_build(&build_root) {
        return;
    }
    for (relative_path, marker) in [
        ("dist/index.html", "ZERO_PAGES_ROOT_MARKER"),
        (
            "dist/docs/getting-started/index.html",
            "ZERO_PAGES_DOCS_MARKER_getting-started",
        ),
    ] {
        let page = build_root.join(relative_path);
        assert!(page.is_file(), "zero-pages build must emit {relative_path}");
        let body = fs::read_to_string(&page).expect("read zero-pages built page");
        assert!(
            body.contains(marker),
            "zero-pages build output {relative_path} must contain {marker:?}; got: {body}"
        );
    }
}

// ---------------------------------------------------------------------------
// #4933 - `.well-known` page routes (physical and injected compiled JS)
// ---------------------------------------------------------------------------

const HTML_OVERLAP_OWNERS: &[(&str, &str)] = &[
    ("/plain/owned", "INJECTED_HTML_OWNER"),
    ("/reverse/owned", "INJECTED_HTML_OWNER"),
    ("/physical/owned", "PHYSICAL_HTML_OWNER"),
    ("/physical/injected", "INJECTED_HTML_OWNER"),
    ("/expanded/generated", "PHYSICAL_EXPANDED_OWNER"),
    ("/injected-expanded/generated", "INJECTED_EXPANDED_OWNER"),
    ("/priority/generated", "PRIORITY_EXPANDED_OWNER"),
];

/// A consumer with a physical `pages/.well-known/test.json.tsx`, a physical
/// `/plain` control, a rejected `pages/.cache/x.tsx`, and compiled-JS package
/// routes injected at `/.well-known/` and `/plain/`: `ai-catalog.json`
/// (`prerender: false`, reflects `?q=`) and `seo.json` (prerendered), plus a
/// `prerender: false` catch-all `/plain/echo/[...rest]` reflecting its param
/// and `?q=` (#4935). An injected
/// `/.well-known/test.json` must lose to the physical page (user wins). The
/// build half uses the Cloudflare adapter so the emitted Worker can be run.
fn write_well_known_fixture(root: &Path) {
    fs::create_dir_all(root).expect("create well-known root");
    let (_nm_handle, embedded_node_modules) =
        zfb::render_pipeline::embedded_node_modules().expect("embedded_node_modules");
    let node_modules = root.join("node_modules");
    copy_dir(&embedded_node_modules, &node_modules).expect("copy embedded node_modules");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let adapter = workspace
        .join("packages/zfb-adapter-cloudflare")
        .canonicalize()
        .expect("adapter package");
    fs::create_dir_all(node_modules.join("@takazudo")).unwrap();
    std::os::unix::fs::symlink(
        &adapter,
        node_modules.join("@takazudo/zfb-adapter-cloudflare"),
    )
    .expect("link adapter");
    fs::create_dir_all(node_modules.join(".bin")).unwrap();
    std::os::unix::fs::symlink(
        "../@takazudo/zfb-adapter-cloudflare/bin/cli.mjs",
        node_modules.join(".bin/zfb-adapter-cloudflare"),
    )
    .expect("link adapter bin");

    let page = |marker: &str| {
        format!(
            "export default function P(_props: unknown, {{ request }}: {{ request: Request }}): string {{\n  \
             return JSON.stringify({{ marker: \"{marker}\", q: new URL(request.url).searchParams.get(\"q\") }});\n}}\n"
        )
    };
    for (rel, marker) in [
        (".well-known/test.json.tsx", "PHYSICAL_WELL_KNOWN_MARKER"),
        ("plain/test.json.tsx", "PHYSICAL_PLAIN_MARKER"),
        (".cache/x.tsx", "REJECTED_CACHE_MARKER"),
    ] {
        let path = root.join("pages").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let source = page(marker);
        let source = if rel == "plain/test.json.tsx" {
            // The CLI recognizes literal flags. This evaluated false must
            // remain SSG in both the native bundle and emitted assets.
            format!("const flag = false;\nexport const prerender = flag;\n{source}")
        } else {
            source
        };
        fs::write(path, source).unwrap();
    }
    fs::write(
        root.join("pages/index.tsx"),
        "export default function Home() { return <html><body>HOME</body></html>; }\n",
    )
    .unwrap();

    fs::create_dir_all(root.join("pkg")).unwrap();
    let html_page = |marker: &str| {
        format!(
            r#"export default function P(_props, {{ request }}) {{
  const q = new URL(request.url).searchParams.get("q");
  return "<html><body>{marker} " + q + "</body></html>";
}}
"#
        )
    };
    let paths = r#"export function paths() { return [{ params: { slug: "generated" } }]; }
"#;
    let ssr = r#"export default function handle(_props, { request }) {
  const url = new URL(request.url);
  return Response.json({ marker: "OVERLAP_SSR", method: request.method, q: url.searchParams.get("q") },
    { headers: { "x-fixture-ssr": "overlap" } });
}
"#;
    for (file, source) in [
        (
            "pages/physical/owned.html",
            "<html><body>PHYSICAL_HTML_OWNER</body></html>".into(),
        ),
        (
            "pages/physical/[slug].js",
            format!("export const prerender = false;\n{ssr}"),
        ),
        (
            "pages/expanded/[slug].js",
            format!("{paths}{}", html_page("PHYSICAL_EXPANDED_OWNER")),
        ),
        (
            "pages/injected-expanded/[...rest].js",
            format!("export const prerender = false;\n{ssr}"),
        ),
        (
            "pages/priority/[...rest].js",
            format!(
                "{}{}",
                r#"export function paths() { return [{ params: { rest: ["generated"] } }]; }"#,
                html_page("PRIORITY_EXPANDED_OWNER")
            ),
        ),
        ("pkg/overlap.mjs", ssr.into()),
        (
            "pkg/html-owner.mjs",
            // injectRoute omitted the flag. The package's re-exported
            // value must not override the registration's SSG default.
            format!(
                "export const prerender = false;\n{}",
                html_page("INJECTED_HTML_OWNER")
            ),
        ),
        (
            "pkg/expanded-owner.mjs",
            format!("{paths}{}", html_page("INJECTED_EXPANDED_OWNER")),
        ),
        ("public/plain/asset.txt", "PUBLIC_OVERLAP_ASSET".into()),
    ] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    // zfb calls a page's default export as `(props, pageContext)`; the
    // incoming Request is `pageContext.request`, never the first argument.
    for (name, marker) in [
        ("ai-catalog.js", "INJECTED_WELL_KNOWN_MARKER"),
        ("plain-catalog.js", "INJECTED_PLAIN_MARKER"),
    ] {
        fs::write(
            root.join("pkg").join(name),
            format!(
                "function catalog(_props, {{ request }}) {{\n  \
                 const q = new URL(request.url).searchParams.get(\"q\");\n  \
                 return Response.json({{ marker: \"{marker}\", q }});\n}}\n\
                 export {{ catalog as default }};\n"
            ),
        )
        .unwrap();
    }
    fs::write(
        root.join("pkg/shadow.js"),
        "function catalog() {\n  \
         return Response.json({ marker: \"INJECTED_SHADOW_MARKER\" });\n}\n\
         export { catalog as default };\n",
    )
    .unwrap();
    fs::write(
        root.join("pkg/echo.js"),
        "function echo({ params }, { request }) {\n  \
         const q = new URL(request.url).searchParams.get(\"q\");\n  \
         return Response.json({ marker: \"INJECTED_ECHO_MARKER\", rest: params.rest, q });\n}\n\
         export { echo as default };\n",
    )
    .unwrap();
    for (name, marker) in [
        ("seo.js", "INJECTED_SSG_WELL_KNOWN_MARKER"),
        ("plain-seo.js", "INJECTED_SSG_PLAIN_MARKER"),
    ] {
        fs::write(
            root.join("pkg").join(name),
            format!(
                "function seo(_props, {{ request }}) {{\n  \
                 return JSON.stringify({{ marker: \"{marker}\", q: new URL(request.url).searchParams.get(\"q\") }});\n}}\n\
                 export {{ seo as default }};\n"
            ),
        )
        .unwrap();
    }
    fs::write(
        root.join("preset.mjs"),
        r#"export default {
  name: "well-known-preset",
  setup({ injectRoute }) {
    injectRoute("/plain/[slug]", "./pkg/overlap.mjs", { prerender: false });
    injectRoute("/plain/owned", "./pkg/html-owner.mjs");
    injectRoute("/reverse/owned", "./pkg/html-owner.mjs");
    injectRoute("/reverse/[slug]", "./pkg/overlap.mjs", { prerender: false });
    injectRoute("/physical/injected", "./pkg/html-owner.mjs");
    injectRoute("/expanded/[...rest]", "./pkg/overlap.mjs", { prerender: false });
    injectRoute("/injected-expanded/[slug]", "./pkg/expanded-owner.mjs");
    injectRoute("/priority/[slug]", "./pkg/overlap.mjs", { prerender: false });
    injectRoute("/.well-known/ai-catalog.json", "./pkg/ai-catalog.js", { prerender: false });
    injectRoute("/plain/ai-catalog.json", "./pkg/plain-catalog.js", { prerender: false });
    injectRoute("/plain/echo/[...rest]", "./pkg/echo.js", { prerender: false });
    injectRoute("/.well-known/seo.json", "./pkg/seo.js");
    injectRoute("/plain/seo.json", "./pkg/plain-seo.js");
    injectRoute("/.well-known/test.json", "./pkg/shadow.js", { prerender: false });
  },
};
"#,
    )
    .unwrap();
    fs::write(
        root.join("zfb.config.json"),
        r#"{ "wind": false, "trailingSlash": true, "plugins": [{ "name": "./preset.mjs" }], "adapter": "@takazudo/zfb-adapter-cloudflare" }
"#,
    )
    .unwrap();
    // The adapter package is looked up from the project root, which needs a package.json.
    fs::write(
        root.join("package.json"),
        r#"{ "name": "well-known-fixture", "private": true, "type": "module" }
"#,
    )
    .unwrap();
}

async fn assert_dev_static_owner(
    client: &reqwest::Client,
    base: &str,
    path: &str,
    marker: &str,
    session: &DevSession,
) {
    let url = format!("{base}{path}?q=must-not-reach-ssg");
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(
        response.status().as_u16(),
        200,
        "GET {url}\n{}",
        session.logs()
    );
    assert!(
        !response.headers().contains_key("x-fixture-ssr"),
        "GET {url} dispatched to SSR"
    );
    let body = response.text().await.unwrap();
    assert!(
        body.contains(marker),
        "GET {url}: expected {marker}, got {body}"
    );
    assert!(
        !body.contains("must-not-reach-ssg"),
        "GET {url} rendered per request: {body}"
    );
    let response = client.head(&url).send().await.unwrap();
    assert_eq!(
        response.status().as_u16(),
        200,
        "HEAD {url}\n{}",
        session.logs()
    );
    assert!(
        !response.headers().contains_key("x-fixture-ssr"),
        "HEAD {url} dispatched to SSR"
    );
    assert!(
        response.bytes().await.unwrap().is_empty(),
        "HEAD {url} returned a body"
    );
}

/// GET an injected `prerender: false` JSON route in dev (#4935) once it
/// serves `marker`, then assert a fresh request answers 200 JSON that
/// reflects the exact `q` query value. Returns the parsed body.
async fn assert_dev_ssr_json(
    client: &reqwest::Client,
    base: &str,
    path: &str,
    q: &str,
    marker: &str,
    session: &DevSession,
) -> serde_json::Value {
    let url = format!("{base}{path}?q={q}");
    poll_until_contains(client, &url, marker, ROUTE_DEADLINE, "dev SSR GET", session).await;
    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 200, "GET {url}\n{}", session.logs());
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        content_type.contains("application/json"),
        "GET {url} content-type {content_type:?}"
    );
    let body: serde_json::Value = serde_json::from_str(&resp.text().await.unwrap())
        .unwrap_or_else(|e| panic!("GET {url} must answer JSON: {e}"));
    assert_eq!(body["marker"], marker, "GET {url}: {body}");
    assert_eq!(
        body["q"], q,
        "GET {url} must reflect this request's query: {body}"
    );
    body
}

/// Every regular file under `root` (symlinks are not followed); empty when
/// `root` does not exist.
fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                out.push(entry.path());
            }
        }
    }
    out
}

/// Level 4: real `zfb dev` serves the physical and prerendered injected
/// `.well-known` routes (GET + HEAD) while the rejected hidden directory and
/// an unknown path 404, and a real `zfb build` prerenders them and emits a
/// Worker that answers the `prerender: false` injected route when executed in
/// Node through `tests/ssr-shared-assets/drive.mjs`. The `prerender: false`
/// injected routes (#4935) answer per request in both dev and the Worker,
/// are never written as static files, and keep answering in dev after a
/// physical-page edit forces a route-table swap.
#[tokio::test(flavor = "multi_thread")]
async fn dev_and_build_e2e_well_known_routes_are_served() {
    let _e2e_lock = CrossBinaryE2eLock::acquire();
    if !node_available() {
        eprintln!("[well_known_e2e] node not on PATH; skipping.");
        return;
    }
    let dev_tmp = tempfile::tempdir().expect("dev tempdir");
    let dev_root = dev_tmp.path().canonicalize().unwrap().join("site");
    write_well_known_fixture(&dev_root);
    let build_tmp = tempfile::tempdir().expect("build tempdir");
    let build_root = build_tmp.path().canonicalize().unwrap().join("site");
    write_well_known_fixture(&build_root);

    let dev_completed = {
        let mut session = spawn_zero_pages_dev(&dev_root);
        let pgid = session.guard.pgid;
        let body = async {
            let boot_start = Instant::now();
            let port = loop {
                if let Some(status) = session.guard.try_exit_status() {
                    panic!(
                        "well-known `zfb dev` exited prematurely ({status:?}).\n{}",
                        session.logs()
                    );
                }
                if let Some(port) = parse_ready_port(&read_log(&session.stdout_path)) {
                    break port;
                }
                assert!(
                    boot_start.elapsed() < BOOT_DEADLINE,
                    "well-known `zfb dev` never became ready.\n{}",
                    session.logs()
                );
                tokio::time::sleep(POLL_INTERVAL).await;
            };
            let base = format!("http://localhost:{port}");
            let client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            poll_until_contains(
                &client,
                &format!("{base}/.well-known/test.json"),
                "PHYSICAL_WELL_KNOWN_MARKER",
                ROUTE_DEADLINE,
                "well-known dev readiness",
                &session,
            )
            .await;
            for (path, marker) in [
                ("/.well-known/test.json", "PHYSICAL_WELL_KNOWN_MARKER"),
                ("/plain/test.json", "PHYSICAL_PLAIN_MARKER"),
                ("/.well-known/seo.json", "INJECTED_SSG_WELL_KNOWN_MARKER"),
                ("/plain/seo.json", "INJECTED_SSG_PLAIN_MARKER"),
            ] {
                assert_dev_static_owner(&client, &base, path, marker, &session).await;
            }

            for &(path, marker) in HTML_OVERLAP_OWNERS {
                for _ in 0..2 {
                    assert_dev_static_owner(&client, &base, &format!("{path}/"), marker, &session)
                        .await;
                    assert_dev_static_owner(&client, &base, path, marker, &session).await;
                }
            }
            assert_dev_static_owner(
                &client,
                &base,
                "/plain/asset.txt",
                "PUBLIC_OVERLAP_ASSET",
                &session,
            )
            .await;
            let post = client
                .post(format!("{base}/plain/test.json?q=post"))
                .send()
                .await
                .unwrap();
            assert_eq!(post.status().as_u16(), 200);
            assert_eq!(post.headers().get("x-fixture-ssr").unwrap(), "overlap");
            let post: serde_json::Value =
                serde_json::from_str(&post.text().await.unwrap()).unwrap();
            assert_eq!(
                post,
                serde_json::json!({ "marker": "OVERLAP_SSR", "method": "POST", "q": "post" })
            );
            for path in [
                "/plain/unowned",
                "/physical/unowned",
                "/expanded/unowned/",
                "/injected-expanded/unowned/",
            ] {
                for q in ["first-overlap", "second-overlap"] {
                    assert_dev_ssr_json(&client, &base, path, q, "OVERLAP_SSR", &session).await;
                }
            }

            let shadowed = client
                .get(format!("{base}/.well-known/test.json"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(!shadowed.contains("INJECTED_SHADOW_MARKER"), "{shadowed}");
            for path in ["/.well-known/missing.json", "/.cache/x"] {
                let resp = client.get(format!("{base}{path}")).send().await.unwrap();
                assert_eq!(
                    resp.status().as_u16(),
                    404,
                    "GET {path}\n{}",
                    session.logs()
                );
            }

            // #4935 — injected `prerender: false` routes answer per request.
            let ssr_catalogs = [
                ("/.well-known/ai-catalog.json", "INJECTED_WELL_KNOWN_MARKER"),
                ("/plain/ai-catalog.json", "INJECTED_PLAIN_MARKER"),
            ];
            for (path, marker) in ssr_catalogs {
                for q in ["first-4935", "second-4935"] {
                    assert_dev_ssr_json(&client, &base, path, q, marker, &session).await;
                }
                let head = client.head(format!("{base}{path}")).send().await.unwrap();
                assert_eq!(
                    head.status().as_u16(),
                    200,
                    "HEAD {path}\n{}",
                    session.logs()
                );
                assert!(
                    head.bytes().await.unwrap().is_empty(),
                    "HEAD {path} must have no body"
                );
            }
            for (path, rest, q) in [
                (
                    "/plain/echo/alpha-seg/beta-seg",
                    "alpha-seg/beta-seg",
                    "echo-one",
                ),
                ("/plain/echo/gamma-seg", "gamma-seg", "echo-two"),
            ] {
                let body =
                    assert_dev_ssr_json(&client, &base, path, q, "INJECTED_ECHO_MARKER", &session)
                        .await;
                assert_eq!(body["rest"], rest, "GET {path}: {body}");
            }

            // SSR responses are never prerendered into the dev scratch tree;
            // the SSG `seo.json` served above proves the walk sees dev output.
            let dev_files = files_under(&dev_root.join(".zfb-build"));
            assert!(
                dev_files
                    .iter()
                    .any(|p| p.file_name().is_some_and(|n| n == "seo.json")),
                "dev must have written the prerendered seo.json under .zfb-build: {dev_files:?}"
            );
            let leaked: Vec<PathBuf> = dev_files
                .into_iter()
                .chain(files_under(&dev_root.join("dist")))
                .filter(|p| {
                    p.file_name().is_some_and(|n| n == "ai-catalog.json")
                        || p.components().any(|c| c.as_os_str() == "unowned")
                        || p.to_string_lossy().contains("alpha-seg")
                        || p.to_string_lossy().contains("gamma-seg")
                })
                .collect();
            assert!(leaked.is_empty(), "SSR routes written as files: {leaked:?}");

            // Edit a physical page so the dev session rebuilds and swaps its
            // route tables, then prove the injected SSR routes survived the
            // swap. Rewriting the same bytes until the first SSE event covers
            // the watcher's startup window (the handshake pattern above).
            let sse = subscribe_sse(&base).await;
            let edited_page = dev_root.join("pages/plain/test.json.tsx");
            let edited_source = "export default function P(): string {\n  \
                 return JSON.stringify({ marker: \"PHYSICAL_PLAIN_EDITED_MARKER\" });\n}\n";
            let stop = Arc::new(AtomicBool::new(false));
            let writer = {
                let stop = Arc::clone(&stop);
                let edited_page = edited_page.clone();
                tokio::spawn(async move {
                    while !stop.load(Ordering::SeqCst) {
                        let _ = fs::write(&edited_page, edited_source);
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                })
            };
            let event = next_sse_event_name(sse, SSE_DEADLINE)
                .await
                .expect("read SSE stream after page edit");
            assert!(
                event.is_some(),
                "page edit produced no SSE event within {}s.\n{}",
                SSE_DEADLINE.as_secs(),
                session.logs()
            );
            poll_until_contains(
                &client,
                &format!("{base}/plain/test.json"),
                "PHYSICAL_PLAIN_EDITED_MARKER",
                ROUTE_DEADLINE,
                "well-known dev edit",
                &session,
            )
            .await;
            stop.store(true, Ordering::SeqCst);
            let _ = writer.await;
            for (path, marker) in ssr_catalogs {
                assert_dev_ssr_json(&client, &base, path, "after-swap-4935", marker, &session)
                    .await;
            }
            let body = assert_dev_ssr_json(
                &client,
                &base,
                "/plain/echo/after-swap",
                "after-swap-echo",
                "INJECTED_ECHO_MARKER",
                &session,
            )
            .await;
            assert_eq!(body["rest"], "after-swap", "{body}");
            assert_dev_static_owner(
                &client,
                &base,
                "/plain/test.json",
                "PHYSICAL_PLAIN_EDITED_MARKER",
                &session,
            )
            .await;
            for &(path, marker) in HTML_OVERLAP_OWNERS {
                assert_dev_static_owner(&client, &base, path, marker, &session).await;
            }

            Outcome::Completed
        };
        match tokio::time::timeout(OVERALL_DEADLINE, body).await {
            Ok(Outcome::Completed) => true,
            Ok(Outcome::Skipped) => false,
            Err(_) => panic!(
                "[watchdog] well-known dev E2E exceeded {}s (pgid {pgid}).\n{}",
                OVERALL_DEADLINE.as_secs(),
                session.logs()
            ),
        }
    };
    if !dev_completed || !run_zero_pages_build(&build_root) {
        return;
    }

    let dist = build_root.join("dist");
    for (rel, marker) in [
        (".well-known/test.json", "PHYSICAL_WELL_KNOWN_MARKER"),
        ("plain/test.json", "PHYSICAL_PLAIN_MARKER"),
        (".well-known/seo.json", "INJECTED_SSG_WELL_KNOWN_MARKER"),
        ("plain/seo.json", "INJECTED_SSG_PLAIN_MARKER"),
    ] {
        let body = fs::read_to_string(dist.join(rel))
            .unwrap_or_else(|e| panic!("build must emit dist/{rel}: {e}"));
        assert!(body.contains(marker), "dist/{rel}: {body}");
    }
    for &(path, marker) in HTML_OVERLAP_OWNERS {
        let file = dist.join(path.trim_start_matches('/')).join("index.html");
        let body = fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        assert!(body.contains(marker), "{}: {body}", file.display());
    }
    assert_eq!(
        fs::read_to_string(dist.join("plain/asset.txt")).unwrap(),
        "PUBLIC_OVERLAP_ASSET"
    );
    assert!(
        !dist.join(".cache").exists(),
        "rejected route must not build"
    );
    for rel in [
        ".well-known/ai-catalog.json",
        "plain/ai-catalog.json",
        "plain/echo",
        "plain/unowned",
        "physical/unowned",
        "expanded/unowned",
        "injected-expanded/unowned",
    ] {
        assert!(
            !dist.join(rel).exists(),
            "prerender: false route must not be emitted as dist/{rel}"
        );
    }
    assert!(
        dist.join("_worker.js").is_file(),
        "adapter must emit _worker.js"
    );

    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let paths = [
        "/.well-known/ai-catalog.json?q=worker-a",
        "/plain/ai-catalog.json?q=worker-b",
        "/plain/echo/alpha-seg/beta-seg?q=worker-c",
        "/.well-known/test.json",
        "/.well-known/missing.json",
    ];
    let mut asset_probes = vec![
        ("/plain/test.json".to_string(), "PHYSICAL_PLAIN_MARKER"),
        ("/plain/seo.json".to_string(), "INJECTED_SSG_PLAIN_MARKER"),
        ("/plain/asset.txt".to_string(), "PUBLIC_OVERLAP_ASSET"),
    ];
    for &(path, marker) in HTML_OVERLAP_OWNERS {
        asset_probes.push((path.to_string(), marker));
        asset_probes.push((format!("{path}/"), marker));
    }
    let mut requests = Vec::new();
    for (path, _) in &asset_probes {
        for method in ["GET", "HEAD"] {
            requests.push((method, format!("{path}?q=must-not-reach-ssg")));
        }
    }
    requests.push(("POST", "/plain/test.json?q=post".into()));
    for path in [
        "/plain/unowned",
        "/physical/unowned",
        "/expanded/unowned",
        "/injected-expanded/unowned",
    ] {
        requests.push(("GET", format!("{path}?q=worker-overlap")));
    }
    let output = Command::new("node")
        .arg(workspace.join("tests/ssr-shared-assets/drive.mjs"))
        .arg(&dist)
        .env("SSR_SHARED_ASSETS_HTTP", "0")
        .env(
            "SSR_SHARED_ASSETS_REQUESTS",
            serde_json::to_string(&requests).unwrap(),
        )
        .env(
            "SSR_SHARED_ASSETS_PATHS",
            serde_json::to_string(&paths).unwrap(),
        )
        .output()
        .expect("run worker driver");
    assert!(
        output.status.success(),
        "worker driver failed\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let driven: serde_json::Value = serde_json::from_slice(&output.stdout).expect("driver JSON");
    for (path, marker) in asset_probes {
        for method in ["GET", "HEAD"] {
            let result = &driven["extra"][format!("{method} {path}?q=must-not-reach-ssg")];
            assert_eq!(result["status"], 200, "worker {method} {path}: {result}");
            assert_eq!(
                result["headers"]["x-zfb-test-asset"], "1",
                "worker {method} {path}: {result}"
            );
            let body = result["body"].as_str().unwrap();
            if method == "HEAD" {
                assert!(body.is_empty(), "worker HEAD {path}: {result}");
            } else {
                assert!(body.contains(marker), "worker GET {path}: {result}");
                assert!(
                    !body.contains("must-not-reach-ssg"),
                    "worker GET {path}: {result}"
                );
            }
        }
    }
    for (method, path) in requests
        .iter()
        .filter(|(_, path)| path.ends_with("q=post") || path.ends_with("q=worker-overlap"))
    {
        let result = &driven["extra"][format!("{method} {path}")];
        assert_eq!(result["status"], 200, "worker {method} {path}: {result}");
        assert_eq!(
            result["headers"]["x-fixture-ssr"], "overlap",
            "worker {method} {path}: {result}"
        );
        assert!(
            result["headers"]["x-zfb-test-asset"].is_null(),
            "worker unexpectedly used ASSETS: {result}"
        );
        let body: serde_json::Value =
            serde_json::from_str(result["body"].as_str().unwrap()).unwrap();
        assert_eq!(
            body["marker"], "OVERLAP_SSR",
            "worker {method} {path}: {result}"
        );
        assert_eq!(body["method"], *method, "worker {method} {path}: {result}");
        assert_eq!(
            body["q"],
            path.split_once("?q=").unwrap().1,
            "worker {method} {path}: {result}"
        );
    }
    let result = &driven["results"]["/.well-known/test.json"];
    assert_eq!(
        result["status"], 200,
        "worker /.well-known/test.json: {result}"
    );
    assert!(
        result["body"]
            .as_str()
            .unwrap_or("")
            .contains("PHYSICAL_WELL_KNOWN_MARKER"),
        "worker /.well-known/test.json: {result}"
    );
    for (path, marker, q, rest) in [
        (
            "/.well-known/ai-catalog.json?q=worker-a",
            "INJECTED_WELL_KNOWN_MARKER",
            "worker-a",
            None,
        ),
        (
            "/plain/ai-catalog.json?q=worker-b",
            "INJECTED_PLAIN_MARKER",
            "worker-b",
            None,
        ),
        (
            "/plain/echo/alpha-seg/beta-seg?q=worker-c",
            "INJECTED_ECHO_MARKER",
            "worker-c",
            Some("alpha-seg/beta-seg"),
        ),
    ] {
        let result = &driven["results"][path];
        assert_eq!(result["status"], 200, "worker {path}: {result}");
        let body: serde_json::Value = serde_json::from_str(result["body"].as_str().unwrap_or(""))
            .unwrap_or_else(|e| panic!("worker {path} must answer JSON ({e}): {result}"));
        assert_eq!(body["marker"], marker, "worker {path}: {body}");
        assert_eq!(body["q"], q, "worker {path}: {body}");
        if let Some(rest) = rest {
            assert_eq!(body["rest"], rest, "worker {path}: {body}");
        }
    }
    assert_eq!(
        driven["results"]["/.well-known/missing.json"]["status"], 404,
        "{driven}"
    );
}
