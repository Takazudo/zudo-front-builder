//! Adapter selection — dispatches the SSR-bundle hand-off to a
//! framework-agnostic deploy-target adapter.
//!
//! ## Why an adapter abstraction
//!
//! `zfb build` always runs the same SSG-render path. What changes per
//! deploy target is the SHAPE of the SSR worker entry the build needs
//! to emit alongside the static HTML:
//!
//! - Cloudflare Workers Static Assets (Pages-compatible):
//!   `dist/_worker.js` wrapping the ESM bundle with
//!   `(request, env, ctx) => Response`.
//! - Node SSR: `dist/server/index.mjs` exporting a Node `http.Server`
//!   handler.
//! - Netlify: `.netlify/functions/<name>.mjs` per route.
//!
//! Each of these lives in its own npm package (`@takazudo/zfb-adapter-*`)
//! that ships a thin CLI: `<bin> bundle <input> --outdir <dir>`. The
//! build orchestrator does not import the adapter directly — it shells
//! out to the CLI so adapters can be installed à la carte without
//! pulling them into the Rust build graph.
//!
//! This module is the dispatch shim. The choice of adapter comes from
//! `zfb.config.json`'s `adapter` field; the package name is opaque to
//! the dispatcher (it runs the package's declared `bin` as `node <bin> bundle …`).
//!
//! ## SSR-without-adapter is a hard error
//!
//! If any route exports `prerender = false` but the project did not
//! configure an adapter, the build cannot produce a deployable artifact
//! for that route. We surface this as an immediate error rather than
//! silently dropping the SSR routes — see [`ensure_no_ssr_without_adapter`].

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use wait_timeout::ChildExt;

use crate::etxtbsy::spawn_with_etxtbsy_retry_blocking;

/// Adapter selection from `zfb.config.json`.
///
/// `None` corresponds to the default `adapter: "none"` (or omitted)
/// — the build emits pure-static `dist/` and rejects any route with
/// `prerender = false`. `Package(name)` selects an npm package whose
/// bin is started with `node`.
///
/// Kept as a flat enum (not a trait) because the dispatch surface is
/// small (one `bundle` subcommand today) and the adapter-side logic
/// lives in the npm package, not in Rust. When a second hook lands
/// (e.g. `deploy`), promote this to a trait + per-adapter struct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdapterChoice {
    /// No adapter configured. SSR routes will be rejected at build
    /// time.
    None,
    /// An npm-published adapter selected by package name (e.g.
    /// `@takazudo/zfb-adapter-cloudflare`).
    Package(String),
}

impl AdapterChoice {
    /// Parse the `adapter` field as written in `zfb.config.json`.
    ///
    /// Accepted shapes:
    /// - `None` / omitted → [`AdapterChoice::None`].
    /// - `Some("none")` → [`AdapterChoice::None`] (canonical "no adapter" form).
    /// - `Some("@scope/name")` or `Some("name")` → [`AdapterChoice::Package`].
    ///
    /// Empty / whitespace-only strings are rejected with a clear error
    /// so a typo in the config doesn't silently fall back to no-adapter.
    pub fn from_config(value: Option<&str>) -> Result<Self> {
        match value {
            None => Ok(AdapterChoice::None),
            Some(v) => {
                let trimmed = v.trim();
                if trimmed.is_empty() {
                    bail!(
                        "adapter: empty string is not a valid value. Use \"none\" to opt out, \
                         or a package name like \"@takazudo/zfb-adapter-cloudflare\"."
                    );
                }
                if trimmed == "none" {
                    return Ok(AdapterChoice::None);
                }
                // Reject anything that doesn't look like a valid npm
                // package name. Important because the value flows into
                // a `node_modules/<name>` lookup and a process argument; while we use
                // `Command` (no shell) so classic shell-injection is
                // not possible, a value starting with `-` would be
                // mis-parsed as an option by a CLI, and stray
                // whitespace / control chars can produce confusing
                // errors. The check below is the npm package-name
                // grammar plus an explicit reject for leading `-`.
                validate_package_name(trimmed)
                    .with_context(|| format!("adapter: invalid package name {trimmed:?}"))?;
                Ok(AdapterChoice::Package(trimmed.to_string()))
            }
        }
    }

    /// True when this is `None`.
    pub fn is_none(&self) -> bool {
        matches!(self, AdapterChoice::None)
    }

    /// Return the package name when this is `Package(_)`.
    pub fn package_name(&self) -> Option<&str> {
        match self {
            AdapterChoice::Package(p) => Some(p.as_str()),
            AdapterChoice::None => None,
        }
    }
}

/// One SSR-only route the adapter dispatcher needs to know about.
///
/// Mirrors [`crate::renderer::SsrRouteEntry`] but the dispatcher uses
/// only `route_key` for the no-adapter error message — `url_path` is
/// included for symmetry with the renderer's manifest shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsrRouteRef<'a> {
    pub route_key: &'a str,
    pub url_path: &'a str,
}

/// Reject builds that have SSR routes but no adapter to handle them.
///
/// Returns `Err` with a message naming the offending route(s) so the
/// user can either remove `prerender = false` or wire up an adapter.
/// The error pinpoints the FIRST SSR route only — once the user fixes
/// that one (or wires the adapter), the build continues and any other
/// SSR routes are picked up at the same time.
pub fn ensure_no_ssr_without_adapter(
    adapter: &AdapterChoice,
    ssr_routes: &[SsrRouteRef<'_>],
) -> Result<()> {
    if !adapter.is_none() {
        return Ok(());
    }
    if ssr_routes.is_empty() {
        return Ok(());
    }
    let first = ssr_routes.first().expect("checked non-empty above");
    let extra = if ssr_routes.len() > 1 {
        format!(" (and {} more)", ssr_routes.len() - 1)
    } else {
        String::new()
    };
    Err(anyhow!(
        "no adapter configured but route {route} requires SSR{extra}. \
         Either set `adapter` in zfb.config.json (e.g. \"@takazudo/zfb-adapter-cloudflare\") \
         or remove `export const prerender = false` from the page.",
        route = first.route_key,
        extra = extra,
    ))
}

/// Output of [`run_adapter_bundle`].
#[derive(Debug, Clone)]
pub struct AdapterBundleOutput {
    /// Stdout captured from the adapter CLI. Surfaced to the user so
    /// the per-adapter "wrote dist/_worker.js" lines are visible in the
    /// build log without us hard-coding the file shape.
    pub stdout: String,
    /// Stderr captured from the adapter CLI. Empty on a clean run.
    pub stderr: String,
}

/// Inputs to [`run_adapter_bundle`].
#[derive(Debug, Clone)]
pub struct AdapterBundleInput {
    /// Project root. The adapter package is looked up from here and the
    /// CLI runs with this as its CWD.
    pub project_root: PathBuf,
    /// Path (absolute or project-relative) to the ESM bundle the
    /// adapter should wrap. Forwarded as a positional arg.
    pub input_bundle: PathBuf,
    /// Output directory the adapter writes its artifact(s) into.
    /// Typically the project's `dist/`.
    pub outdir: PathBuf,
    /// Wasm files emitted beside [`Self::input_bundle`] by esbuild's
    /// `.wasm=copy` loader. Every relative path is interpreted from the
    /// input bundle's parent directory, preserving the bundle-relative
    /// contract on [`crate::bundler::BundlerOutput`].
    ///
    /// Adapters receive each path as a repeated `--asset <path>` argument
    /// and are responsible for copying the referenced module into their
    /// target-specific package layout.
    pub emitted_wasm_assets: Vec<PathBuf>,
}

/// Invoke the adapter package's CLI to wrap the SSR bundle.
///
/// The dispatcher does NOT know the per-adapter file shape (e.g.
/// Cloudflare's `_worker.js` vs Node's `server/index.mjs`). It only
/// pins the CLI contract:
///
/// ```text
/// <package-bin> bundle <input> --outdir <outdir> [--asset <path>]...
/// ```
///
/// The bin comes from the installed package's `package.json`, so any
/// package manager that writes `node_modules` works. A missing package
/// is reported with an install command naming it.
///
/// `runner` is an indirection seam used in tests to assert the dispatch
/// shape without spawning a real subprocess. Production calls
/// [`run_adapter_bundle`] which threads in [`DefaultAdapterRunner`].
pub fn run_adapter_bundle(
    adapter: &AdapterChoice,
    input: AdapterBundleInput,
) -> Result<AdapterBundleOutput> {
    run_adapter_bundle_with(adapter, input, &DefaultAdapterRunner)
}

/// Indirection seam over the adapter process so unit tests can verify the
/// dispatch shape without spawning a real subprocess.
pub trait AdapterRunner {
    fn run(&self, package: &str, input: &AdapterBundleInput) -> Result<AdapterBundleOutput>;
}

/// Production runner — runs the adapter package's declared `bin` with Node.
pub struct DefaultAdapterRunner;

impl AdapterRunner for DefaultAdapterRunner {
    fn run(&self, package: &str, input: &AdapterBundleInput) -> Result<AdapterBundleOutput> {
        let script = resolve_package_bin(package, &input.project_root)?;
        let mut cmd = adapter_command(&script, input);

        let output = run_capturing(&mut cmd).map_err(|err| {
            if is_not_found(&err) {
                anyhow!(
                    "the adapter `{package}` needs Node.js, but `node` was not found on PATH. \
                     Install Node.js (https://nodejs.org/) and run `zfb build` again."
                )
            } else {
                err.context(format!(
                    "spawning `node {} bundle ...` for adapter {package}",
                    script.display()
                ))
            }
        })?;

        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        if !output.status.success() {
            bail!(
                "adapter `{package}` failed (exit {status}): {stderr}",
                status = output.status,
                stderr = stderr.trim(),
            );
        }

        Ok(AdapterBundleOutput { stdout, stderr })
    }
}

fn is_not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

/// Executable suffixes tried in each PATH directory. Windows package managers
/// install `pnpm.exe` (mise, standalone), `pnpm.cmd` (npm, corepack) or a
/// `.bat` shim, plus an extensionless POSIX script that CreateProcess cannot
/// start, so the extensionless name is never tried there.
fn executable_extensions(windows: bool) -> &'static [&'static str] {
    if windows {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    }
}

fn find_program_in(path: &std::ffi::OsStr, name: &str, windows: bool) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| {
        executable_extensions(windows)
            .iter()
            .map(|ext| dir.join(format!("{name}{ext}")))
            .find(|candidate| candidate.is_file())
    })
}

/// Look `name` up on PATH the way a shell would, keeping PATH order and trying
/// the platform's executable suffixes in each directory.
pub fn find_program_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_program_in(&path, name, cfg!(windows))
}

/// Program to spawn for `pnpm`: the resolved PATH entry, or the bare name so a
/// missing pnpm still surfaces as `ErrorKind::NotFound` from `spawn`.
pub fn pnpm_program() -> PathBuf {
    find_program_on_path("pnpm").unwrap_or_else(|| PathBuf::from("pnpm"))
}

/// Program to spawn for `node`, resolved the same way as [`pnpm_program`].
pub fn node_program() -> PathBuf {
    find_program_on_path("node").unwrap_or_else(|| PathBuf::from("node"))
}

/// Locate the script an installed npm package declares as its `bin`.
///
/// Walks up from `project_root` to the nearest `node_modules/<package>` (the
/// lookup Node itself uses, so pnpm, npm, yarn and bun layouts all work) and
/// reads the `bin` field: a string, or a map whose entry is named after the
/// package's unscoped name (or its only entry).
pub fn resolve_package_bin(package: &str, project_root: &Path) -> Result<PathBuf> {
    let package_dir = project_root
        .ancestors()
        .map(|dir| dir.join("node_modules").join(package))
        .find(|dir| dir.join("package.json").is_file())
        .ok_or_else(|| {
            anyhow!(
                "the adapter `{package}` is not installed: no node_modules/{package}/package.json \
                 was found in {} or any parent folder. Install it in the project \
                 (for example `pnpm add -D {package}` or `npm install -D {package}`).",
                project_root.display()
            )
        })?;
    let manifest_path = package_dir.join("package.json");
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&manifest_path)
            .with_context(|| format!("reading {}", manifest_path.display()))?,
    )
    .with_context(|| format!("parsing {}", manifest_path.display()))?;
    let bin_name = bin_name_for_package(package);
    let relative = match manifest.get("bin") {
        Some(serde_json::Value::String(path)) => Some(path.as_str()),
        Some(serde_json::Value::Object(map)) => map
            .get(bin_name)
            .or_else(|| (map.len() == 1).then(|| map.values().next()).flatten())
            .and_then(serde_json::Value::as_str),
        _ => None,
    }
    .ok_or_else(|| {
        anyhow!(
            "{} declares no `bin` entry named `{bin_name}`, so zfb cannot start the adapter `{package}`.",
            manifest_path.display()
        )
    })?;
    let script = Path::new(relative)
        .components()
        .filter(|part| !matches!(part, std::path::Component::CurDir))
        .fold(package_dir.clone(), |path, part| path.join(part));
    if !script.is_file() {
        bail!(
            "the adapter `{package}` declares bin `{relative}`, but {} does not exist. \
             Reinstall the package.",
            script.display()
        );
    }
    Ok(script)
}

/// Construct the adapter CLI command independently from process execution so
/// the repeated asset forwarding contract stays unit-testable. The script is
/// started by `node` directly rather than through a package manager: it needs
/// no pnpm, and a pnpm placeholder without a shebang (pnpm/pnpm#16594) cannot
/// break it.
fn adapter_command(script: &Path, input: &AdapterBundleInput) -> Command {
    let mut cmd = Command::new(node_program());
    cmd.current_dir(&input.project_root);
    cmd.arg(script);
    cmd.arg("bundle");
    cmd.arg(&input.input_bundle);
    cmd.arg("--outdir");
    cmd.arg(&input.outdir);
    for asset in &input.emitted_wasm_assets {
        cmd.arg("--asset");
        cmd.arg(asset);
    }
    cmd
}

/// Run `cmd`, capturing stdout and stderr without reading inherited-pipe
/// write-ends to EOF.
///
/// `Command::output()` blocks until every write-end of the child's
/// stdout/stderr pipes is closed — meaning any grandchild that inherits
/// those fds (e.g. a detached node process spawned by pnpm) holds the
/// build forever at low CPU. This helper avoids the problem by routing
/// stdout/stderr through temp files and using `child.wait()` (reaps the
/// direct child the instant it exits) rather than reading pipes to EOF.
///
/// A generous timeout guards against the direct child wedging entirely.
/// On overrun the child is killed and an error is returned.
pub(crate) fn run_capturing(cmd: &mut Command) -> Result<Output> {
    // 5-minute deadline — generous backstop for slow pnpm/esbuild runs;
    // this is a wedge guard, not a performance bound.
    const TIMEOUT: Duration = Duration::from_secs(300);

    let mut stdout_file = tempfile::tempfile().context("creating stdout temp file")?;
    let mut stderr_file = tempfile::tempfile().context("creating stderr temp file")?;

    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::from(
        stdout_file
            .try_clone()
            .context("cloning stdout temp file")?,
    ));
    cmd.stderr(Stdio::from(
        stderr_file
            .try_clone()
            .context("cloning stderr temp file")?,
    ));

    // Bounded ETXTBSY retry (issue #2380). `run_esbuild` (bundler.rs) reaches
    // its esbuild subprocess through this helper, so this is where the main
    // bundler's spawn meets the same just-written-binary race the plugin
    // bundler hit in #2378 — see `crate::etxtbsy` for why only
    // `ExecutableFileBusy` is retried and why doing so is side-effect free.
    // This helper's other caller (the adapter's `node`) is covered too:
    // node is not a freshly-written binary, so the branch simply never fires
    // there. Non-ETXTBSY failures keep this context's wording and
    // first-attempt latency, here and in every caller that wraps it further.
    let mut child =
        spawn_with_etxtbsy_retry_blocking(|| cmd.spawn()).context("spawning subprocess")?;

    let status = match child
        .wait_timeout(TIMEOUT)
        .context("waiting for subprocess")?
    {
        Some(s) => s,
        None => {
            // Direct child did not exit within the deadline. Kill it and
            // surface a clear diagnostic rather than hanging indefinitely.
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "subprocess did not exit within {}s — killed",
                TIMEOUT.as_secs()
            );
        }
    };

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    stdout_file
        .seek(SeekFrom::Start(0))
        .context("seeking stdout temp file")?;
    stdout_file
        .read_to_end(&mut stdout)
        .context("reading stdout temp file")?;
    stderr_file
        .seek(SeekFrom::Start(0))
        .context("seeking stderr temp file")?;
    stderr_file
        .read_to_end(&mut stderr)
        .context("reading stderr temp file")?;

    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Drive the dispatch through a custom [`AdapterRunner`]. Production
/// calls [`run_adapter_bundle`] which uses [`DefaultAdapterRunner`].
pub fn run_adapter_bundle_with<R: AdapterRunner>(
    adapter: &AdapterChoice,
    input: AdapterBundleInput,
    runner: &R,
) -> Result<AdapterBundleOutput> {
    let package = match adapter {
        AdapterChoice::None => bail!(
            "run_adapter_bundle called with AdapterChoice::None — \
             callers should branch on `is_none()` first"
        ),
        AdapterChoice::Package(p) => p.as_str(),
    };
    if !input.project_root.is_dir() {
        bail!(
            "adapter dispatch: project_root does not exist or is not a directory: {}",
            input.project_root.display()
        );
    }
    if !input.input_bundle.is_file() {
        bail!(
            "adapter dispatch: input bundle does not exist: {}",
            input.input_bundle.display()
        );
    }
    runner.run(package, &input)
}

/// Reject adapter strings that aren't valid-looking npm package names.
///
/// Tightened beyond strict npm grammar in two places:
/// - Leading `-` is rejected so a config typo can't be parsed as a CLI
///   option by a CLI.
/// - Whitespace, quotes, semicolons, backticks, and shell metacharacters
///   are rejected. We use [`std::process::Command`] (no shell) so
///   metacharacters can't actually inject commands today, but reject
///   them anyway so the error surfaces at config-load time rather than
///   becoming a confusing spawn error later.
///
/// Accepted shape: scoped (`@scope/name`) or unscoped (`name`), where
/// each segment matches `[a-z0-9._-]+` and the first char is
/// alphanumeric. Mirrors npm's package-name validator (the practical
/// subset — we don't need historical-compatibility uppercase).
fn validate_package_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("must not be empty");
    }
    if name.starts_with('-') {
        bail!("must not start with '-' (would be parsed as a CLI option)");
    }
    let mut segments: Vec<&str> = Vec::new();
    if let Some(stripped) = name.strip_prefix('@') {
        let slash = stripped
            .find('/')
            .ok_or_else(|| anyhow!("scoped package must contain a '/'"))?;
        let scope = &stripped[..slash];
        let rest = &stripped[slash + 1..];
        if scope.is_empty() {
            bail!("scope (between '@' and '/') must not be empty");
        }
        if rest.is_empty() {
            bail!("package name (after '/') must not be empty");
        }
        segments.push(scope);
        segments.push(rest);
    } else {
        segments.push(name);
    }
    for seg in segments {
        if !seg
            .chars()
            .next()
            .map(|c| c.is_ascii_alphanumeric())
            .unwrap_or(false)
        {
            bail!("segment {seg:?} must start with a letter or digit");
        }
        for c in seg.chars() {
            let ok = c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
            if !ok {
                bail!("segment {seg:?} contains disallowed character {c:?}");
            }
        }
    }
    Ok(())
}

/// Derive the bin name to invoke for a given adapter package.
///
/// Scoped packages (`@scope/foo`) → `foo`. Non-scoped → the name
/// verbatim. The convention is documented in the
/// `@takazudo/zfb-adapter-*` packages' `package.json` (`bin` key).
fn bin_name_for_package(package: &str) -> &str {
    if let Some(stripped) = package.strip_prefix('@') {
        if let Some(slash) = stripped.find('/') {
            return &stripped[slash + 1..];
        }
    }
    package
}

/// Small utility used by [`Path`]-aware callers.
#[allow(dead_code)]
pub(crate) fn path_to_string_lossy(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use tempfile::tempdir;

    #[test]
    fn from_config_defaults_to_none_when_omitted() {
        assert_eq!(
            AdapterChoice::from_config(None).unwrap(),
            AdapterChoice::None
        );
    }

    #[test]
    fn from_config_canonical_none_string_yields_none() {
        assert_eq!(
            AdapterChoice::from_config(Some("none")).unwrap(),
            AdapterChoice::None
        );
    }

    #[test]
    fn from_config_package_name_yields_package() {
        assert_eq!(
            AdapterChoice::from_config(Some("@takazudo/zfb-adapter-cloudflare")).unwrap(),
            AdapterChoice::Package("@takazudo/zfb-adapter-cloudflare".to_string()),
        );
    }

    #[test]
    fn from_config_empty_string_is_rejected() {
        let err = AdapterChoice::from_config(Some("   ")).unwrap_err();
        assert!(format!("{err}").contains("empty string"));
    }

    #[test]
    fn ensure_no_ssr_without_adapter_passes_when_no_routes() {
        let res = ensure_no_ssr_without_adapter(&AdapterChoice::None, &[]);
        assert!(res.is_ok());
    }

    #[test]
    fn ensure_no_ssr_without_adapter_passes_when_adapter_set_even_with_routes() {
        let route = SsrRouteRef {
            route_key: "/api/foo",
            url_path: "/api/foo",
        };
        let res =
            ensure_no_ssr_without_adapter(&AdapterChoice::Package("anything".into()), &[route]);
        assert!(res.is_ok());
    }

    #[test]
    fn ensure_no_ssr_without_adapter_errors_when_routes_present_and_no_adapter() {
        let routes = vec![
            SsrRouteRef {
                route_key: "/api/foo",
                url_path: "/api/foo",
            },
            SsrRouteRef {
                route_key: "/api/bar",
                url_path: "/api/bar",
            },
        ];
        let err = ensure_no_ssr_without_adapter(&AdapterChoice::None, &routes).unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("/api/foo"), "{msg}");
        assert!(msg.contains("and 1 more"), "{msg}");
        assert!(msg.contains("@takazudo/zfb-adapter-cloudflare"), "{msg}");
    }

    #[test]
    fn bin_name_for_package_handles_scoped_and_unscoped() {
        assert_eq!(
            bin_name_for_package("@takazudo/zfb-adapter-cloudflare"),
            "zfb-adapter-cloudflare"
        );
        assert_eq!(bin_name_for_package("zfb-adapter-foo"), "zfb-adapter-foo");
    }

    #[test]
    fn from_config_rejects_leading_dash_to_block_pnpm_option_confusion() {
        // A config typo like "-rm" must be rejected at parse time so
        // it can't reach a process argument where it would be
        // interpreted as a CLI option.
        let err = AdapterChoice::from_config(Some("-rm")).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("invalid package name"), "{msg}");
        assert!(msg.contains("CLI option") || msg.contains("'-'"), "{msg}");
    }

    #[test]
    fn from_config_rejects_shell_metacharacters() {
        // Even though the dispatcher uses Command (no shell), reject
        // metachars so a config typo surfaces a clean parse-time
        // error rather than a confusing spawn error later.
        for bad in [
            "foo;rm -rf /",
            "foo bar",
            "foo&bar",
            "foo$bar",
            "foo`bar`",
            "foo\\bar",
            "foo\nbar",
        ] {
            let err = AdapterChoice::from_config(Some(bad)).unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("invalid package name"),
                "expected invalid-package-name error for {bad:?}, got: {msg}"
            );
        }
    }

    #[test]
    fn from_config_rejects_malformed_scoped_names() {
        for bad in ["@scope", "@/foo", "@scope/", "@", "@scope/with/slashes"] {
            let err = AdapterChoice::from_config(Some(bad)).unwrap_err();
            assert!(format!("{err:#}").contains("invalid package name"), "{bad}");
        }
    }

    #[test]
    fn from_config_accepts_canonical_names() {
        for ok in [
            "@takazudo/zfb-adapter-cloudflare",
            "zfb-adapter-cloudflare",
            "foo.bar",
            "@a/b",
        ] {
            assert!(
                AdapterChoice::from_config(Some(ok)).is_ok(),
                "expected {ok} to validate"
            );
        }
    }

    /// Fake runner that records dispatch arguments so the callers's
    /// orchestration can be asserted without spawning node.
    struct FakeRunner {
        calls: RefCell<Vec<(String, AdapterBundleInput)>>,
    }
    impl FakeRunner {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
            }
        }
    }
    impl AdapterRunner for FakeRunner {
        fn run(&self, package: &str, input: &AdapterBundleInput) -> Result<AdapterBundleOutput> {
            self.calls
                .borrow_mut()
                .push((package.to_string(), input.clone()));
            Ok(AdapterBundleOutput {
                stdout: format!("fake adapter {package} ok\n"),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn run_adapter_bundle_with_dispatches_to_runner() {
        let tmp = tempdir().unwrap();
        let bundle = tmp.path().join("bundle.mjs");
        std::fs::write(&bundle, "// stub\n").unwrap();
        let input = AdapterBundleInput {
            project_root: tmp.path().to_path_buf(),
            input_bundle: bundle.clone(),
            outdir: tmp.path().join("dist"),
            emitted_wasm_assets: Vec::new(),
        };
        let runner = FakeRunner::new();
        let out = run_adapter_bundle_with(
            &AdapterChoice::Package("@takazudo/zfb-adapter-cloudflare".into()),
            input.clone(),
            &runner,
        )
        .unwrap();
        assert!(out.stdout.contains("fake adapter"));
        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "@takazudo/zfb-adapter-cloudflare");
        assert_eq!(calls[0].1.input_bundle, bundle);
    }

    #[test]
    fn run_adapter_bundle_with_rejects_none_choice() {
        let tmp = tempdir().unwrap();
        let bundle = tmp.path().join("b.mjs");
        std::fs::write(&bundle, "//").unwrap();
        let input = AdapterBundleInput {
            project_root: tmp.path().to_path_buf(),
            input_bundle: bundle,
            outdir: tmp.path().join("dist"),
            emitted_wasm_assets: Vec::new(),
        };
        let runner = FakeRunner::new();
        let err = run_adapter_bundle_with(&AdapterChoice::None, input, &runner).unwrap_err();
        assert!(format!("{err}").contains("AdapterChoice::None"));
    }

    #[test]
    fn run_adapter_bundle_with_rejects_missing_input_bundle() {
        let tmp = tempdir().unwrap();
        let input = AdapterBundleInput {
            project_root: tmp.path().to_path_buf(),
            input_bundle: tmp.path().join("does-not-exist.mjs"),
            outdir: tmp.path().join("dist"),
            emitted_wasm_assets: Vec::new(),
        };
        let runner = FakeRunner::new();
        let err =
            run_adapter_bundle_with(&AdapterChoice::Package("anything".into()), input, &runner)
                .unwrap_err();
        assert!(format!("{err}").contains("does not exist"));
    }

    #[test]
    fn adapter_command_forwards_each_emitted_wasm_asset() {
        let tmp = tempdir().unwrap();
        let input = AdapterBundleInput {
            project_root: tmp.path().to_path_buf(),
            input_bundle: tmp.path().join(".zfb-build/bundle-runtime.mjs"),
            outdir: tmp.path().join("dist"),
            emitted_wasm_assets: vec![
                PathBuf::from("alpha-a1b2c3d4.wasm"),
                PathBuf::from("nested/beta-e5f6a7b8.wasm"),
            ],
        };

        let script = tmp
            .path()
            .join("node_modules/@takazudo/zfb-adapter-cloudflare/bin/cli.mjs");
        let command = adapter_command(&script, &input);
        assert_eq!(command.get_program(), node_program().as_os_str());
        assert_eq!(command.get_current_dir(), Some(tmp.path()));
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let expected_args = vec![
            script.to_string_lossy().into_owned(),
            "bundle".to_owned(),
            input.input_bundle.to_string_lossy().into_owned(),
            "--outdir".to_owned(),
            input.outdir.to_string_lossy().into_owned(),
            "--asset".to_owned(),
            "alpha-a1b2c3d4.wasm".to_owned(),
            "--asset".to_owned(),
            "nested/beta-e5f6a7b8.wasm".to_owned(),
        ];
        assert_eq!(args, expected_args);
    }

    fn write_package(root: &Path, package: &str, manifest: &str, bin: Option<&str>) -> PathBuf {
        let dir = root.join("node_modules").join(package);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("package.json"), manifest).unwrap();
        if let Some(bin) = bin {
            std::fs::write(dir.join(bin), "// cli\n").unwrap();
        }
        dir
    }

    #[test]
    fn resolve_package_bin_reads_the_named_entry_of_a_bin_map() {
        let tmp = tempdir().unwrap();
        let dir = write_package(
            tmp.path(),
            "@takazudo/zfb-adapter-cloudflare",
            r#"{"bin":{"other":"./bin/other.mjs","zfb-adapter-cloudflare":"./bin/cli.mjs"}}"#,
            Some("bin/cli.mjs"),
        );
        std::fs::write(dir.join("bin/other.mjs"), "").unwrap();
        let script = resolve_package_bin("@takazudo/zfb-adapter-cloudflare", tmp.path()).unwrap();
        assert_eq!(script, dir.join("bin").join("cli.mjs"));
    }

    #[test]
    fn resolve_package_bin_accepts_a_string_bin_and_a_single_entry_map() {
        let tmp = tempdir().unwrap();
        let dir = write_package(
            tmp.path(),
            "adapter-a",
            r#"{"bin":"bin/cli.mjs"}"#,
            Some("bin/cli.mjs"),
        );
        assert_eq!(
            resolve_package_bin("adapter-a", tmp.path()).unwrap(),
            dir.join("bin/cli.mjs")
        );
        let dir = write_package(
            tmp.path(),
            "@x/adapter-b",
            r#"{"bin":{"renamed":"bin/cli.mjs"}}"#,
            Some("bin/cli.mjs"),
        );
        assert_eq!(
            resolve_package_bin("@x/adapter-b", tmp.path()).unwrap(),
            dir.join("bin/cli.mjs")
        );
    }

    #[test]
    fn resolve_package_bin_walks_up_to_a_hoisted_node_modules() {
        let tmp = tempdir().unwrap();
        let dir = write_package(
            tmp.path(),
            "adapter-a",
            r#"{"bin":"bin/cli.mjs"}"#,
            Some("bin/cli.mjs"),
        );
        let project = tmp.path().join("apps/site");
        std::fs::create_dir_all(&project).unwrap();
        assert_eq!(
            resolve_package_bin("adapter-a", &project).unwrap(),
            dir.join("bin/cli.mjs")
        );
    }

    #[test]
    fn resolve_package_bin_names_the_install_command_when_missing() {
        let tmp = tempdir().unwrap();
        let err = resolve_package_bin("@takazudo/zfb-adapter-cloudflare", tmp.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("is not installed"), "{err}");
        assert!(
            err.contains("pnpm add -D @takazudo/zfb-adapter-cloudflare"),
            "{err}"
        );
        assert!(
            err.contains("npm install -D @takazudo/zfb-adapter-cloudflare"),
            "{err}"
        );
    }

    #[test]
    fn resolve_package_bin_rejects_a_missing_or_absent_bin() {
        let tmp = tempdir().unwrap();
        write_package(tmp.path(), "no-bin", r#"{"name":"no-bin"}"#, None);
        let err = resolve_package_bin("no-bin", tmp.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("declares no `bin` entry"), "{err}");

        write_package(
            tmp.path(),
            "ambiguous",
            r#"{"bin":{"a":"bin/a.mjs","b":"bin/b.mjs"}}"#,
            None,
        );
        let err = resolve_package_bin("ambiguous", tmp.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("declares no `bin` entry"), "{err}");

        write_package(tmp.path(), "gone", r#"{"bin":"bin/cli.mjs"}"#, None);
        let err = resolve_package_bin("gone", tmp.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not exist"), "{err}");
    }

    #[test]
    fn windows_lookup_finds_exe_cmd_and_bat_but_never_the_posix_script() {
        let tmp = tempdir().unwrap();
        let exe_dir = tmp.path().join("mise");
        let cmd_dir = tmp.path().join("npm");
        let bat_dir = tmp.path().join("bat");
        let posix_dir = tmp.path().join("posix");
        for dir in [&exe_dir, &cmd_dir, &bat_dir, &posix_dir] {
            std::fs::create_dir_all(dir).unwrap();
            // Every package manager also drops an extensionless POSIX script.
            std::fs::write(dir.join("pnpm"), "#!/bin/sh\n").unwrap();
        }
        std::fs::write(exe_dir.join("pnpm.exe"), "").unwrap();
        std::fs::write(cmd_dir.join("pnpm.cmd"), "").unwrap();
        std::fs::write(bat_dir.join("pnpm.bat"), "").unwrap();
        let path_of = |dirs: &[&PathBuf]| std::env::join_paths(dirs.iter()).unwrap();

        assert_eq!(
            find_program_in(&path_of(&[&exe_dir]), "pnpm", true),
            Some(exe_dir.join("pnpm.exe"))
        );
        assert_eq!(
            find_program_in(&path_of(&[&cmd_dir]), "pnpm", true),
            Some(cmd_dir.join("pnpm.cmd"))
        );
        assert_eq!(
            find_program_in(&path_of(&[&bat_dir]), "pnpm", true),
            Some(bat_dir.join("pnpm.bat"))
        );
        assert_eq!(find_program_in(&path_of(&[&posix_dir]), "pnpm", true), None);
        // PATH order wins over suffix order.
        assert_eq!(
            find_program_in(&path_of(&[&posix_dir, &cmd_dir, &exe_dir]), "pnpm", true),
            Some(cmd_dir.join("pnpm.cmd"))
        );
        // A directory named like the tool is not the tool.
        std::fs::create_dir_all(posix_dir.join("pnpm.exe")).unwrap();
        assert_eq!(find_program_in(&path_of(&[&posix_dir]), "pnpm", true), None);
    }

    #[test]
    fn unix_lookup_uses_the_extensionless_name() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("pnpm"), "#!/bin/sh\n").unwrap();
        let path = std::env::join_paths([tmp.path()]).unwrap();
        assert_eq!(
            find_program_in(&path, "pnpm", false),
            Some(tmp.path().join("pnpm"))
        );
        assert_eq!(find_program_in(&path, "node", false), None);
    }

    /// Verify that run_capturing returns promptly even when the direct
    /// child has exited but a backgrounded grandchild still holds the
    /// inherited pipe write-end open.
    ///
    /// The grandchild (`sleep 30 &`) inherits the write-end of the stdout
    /// temp file's clone passed to the child shell. With the old
    /// `cmd.output()` approach this would block for 30 s; with
    /// run_capturing it must return the moment `sh` exits (0 s + noise).
    ///
    /// The test wraps the call in its own 5-second watchdog so a
    /// regression produces a RED test rather than a hung CI job.
    #[cfg(unix)]
    #[test]
    fn run_capturing_returns_promptly_when_grandchild_holds_pipe_open() {
        use std::sync::mpsc;
        use std::thread;

        let (tx, rx) = mpsc::channel::<Result<std::process::Output>>();

        thread::spawn(move || {
            // `sleep 30 &` backgrounds a grandchild that keeps the inherited
            // file descriptor open after sh exits. run_capturing must NOT
            // wait for the grandchild — it waits only on the direct child.
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg("sleep 30 & exit 0");
            let _ = tx.send(run_capturing(&mut cmd));
        });

        let result = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("run_capturing did not return within 5 s — pipe-EOF hang regression");

        let output = result.expect("run_capturing returned an error");
        assert!(
            output.status.success(),
            "sh exited non-zero: {}",
            output.status
        );
    }

    /// The ETXTBSY retry (#2380) wraps this helper's `spawn()`, which is the
    /// path `bundler::run_esbuild` takes. A missing binary is `NotFound`, not
    /// `ExecutableFileBusy`, so it must still surface immediately with the
    /// locked context — unretried, and with its `io::ErrorKind` intact for
    /// callers that inspect the cause. The retry loop's own bound and
    /// classification are pinned in `crate::etxtbsy`.
    #[test]
    fn run_capturing_reports_a_missing_binary_immediately_with_the_locked_context() {
        let mut cmd = Command::new("/nonexistent/zfb-run-capturing-test-binary");
        let err = run_capturing(&mut cmd).expect_err("spawning a nonexistent binary must fail");

        assert_eq!(err.to_string(), "spawning subprocess");
        let io_err = err
            .downcast_ref::<std::io::Error>()
            .expect("the cause must still be the raw io::Error");
        assert_eq!(io_err.kind(), std::io::ErrorKind::NotFound);
    }
}
