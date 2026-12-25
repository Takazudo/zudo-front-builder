//! Structured CLI output helpers (logging, progress, error formatting).
//!
//! This module is a small toolkit used by the `zfb` command implementations
//! (`dev`, `build`, `preview`, `new`). It centralises:
//!
//! * Coloured status logging (`info`, `success`, `warn`, `error`, `ready`).
//! * User-friendly multi-line error rendering for `anyhow::Error`
//!   ([`format_error`]).
//!
//! All colour output respects the `NO_COLOR` convention. Internally, the
//! formatting helpers delegate to [`owo_colors`] with the `supports-colors`
//! feature enabled, so when the relevant stream is not a TTY, or `NO_COLOR`
//! is set, no ANSI escape codes are emitted.
//!
//! The helpers print to `stdout` for informational output (`info`,
//! `success`, `ready`) and to `stderr` for `warn` / `error`, matching
//! conventional Unix CLI behaviour.

use std::net::IpAddr;

use owo_colors::{OwoColorize, Stream};

// ---------------------------------------------------------------------------
// Status logging
// ---------------------------------------------------------------------------

/// Format an informational status line ("info <msg>") with a dim cyan label.
///
/// Pure formatter used internally by [`info`] and exercised by the unit tests.
fn fmt_info(msg: &str) -> String {
    let label = "info".if_supports_color(Stream::Stdout, |t| t.cyan().to_string());
    format!("{} {}", label, msg)
}

/// Format a success status line with a green checkmark prefix.
fn fmt_success(msg: &str) -> String {
    let mark = "✓".if_supports_color(Stream::Stdout, |t| t.green().to_string());
    format!("{} {}", mark, msg)
}

/// Format a warning status line with a yellow `⚠` prefix.
fn fmt_warn(msg: &str) -> String {
    let mark = "⚠".if_supports_color(Stream::Stderr, |t| t.yellow().to_string());
    format!("{} {}", mark, msg)
}

/// Format an error status line with a red `✗` prefix.
fn fmt_error(msg: &str) -> String {
    let mark = "✗".if_supports_color(Stream::Stderr, |t| t.red().to_string());
    format!("{} {}", mark, msg)
}

/// Format a "ready" line that highlights a server URL.
fn fmt_ready(url: &str) -> String {
    let arrow = "→".if_supports_color(Stream::Stdout, |t| t.green().to_string());
    let url_styled = url.if_supports_color(Stream::Stdout, |t| t.bold().to_string());
    format!("{} ready on {}", arrow, url_styled)
}

/// Format the loud "watcher may be dead" warning for a `TimedOut`
/// watcher-liveness self-check verdict (issue #1718, epic #1716).
///
/// This is FSEvents-motivated (a stalled macOS FSEvents stream silently
/// killing hot-reload is the reported symptom, issue #1687), but the
/// self-check itself is backend-agnostic — it runs the identical handshake
/// against inotify on Linux — so the wording names the hot-reload
/// consequence plus the common real-world causes rather than blaming
/// FSEvents specifically. `pub(crate)` (not private, unlike the other
/// `fmt_*` helpers above) because `commands::dev` reuses this exact text
/// as the decision output of its own pure verdict-to-warning mapping — see
/// `commands::dev::watcher_liveness_warning_for`.
///
/// `backend` is the backend the probe actually drove (issue #2174, codex
/// review finding): a session already running
/// [`zfb_watcher::WatchBackend::Poll`] must not be told to enable
/// `watchPollFallback` — it already is — so the remedy line names the
/// interval/reachability angle instead of repeating advice that has no
/// effect.
pub(crate) fn fmt_watcher_liveness_timed_out(backend: zfb_watcher::WatchBackend) -> String {
    let remedy = match backend {
        zfb_watcher::WatchBackend::Native => {
            "If the problem persists, try setting `watchPollFallback: true` in \
             `zfb.config.ts` to fall back to a poll-based watcher instead of \
             relying on native filesystem-change notifications."
        }
        zfb_watcher::WatchBackend::Poll { .. } => {
            "`watchPollFallback` is already enabled, so this isn't a native \
             filesystem-notification problem — try raising `watchPollIntervalMs`, \
             or check whether the watched directories are otherwise unreachable \
             from this process (e.g. a network mount that dropped)."
        }
    };
    format!(
        "hot-reload looks dead on this machine: the dev server's own watcher \
         self-check did not observe a filesystem change within its deadline, \
         so editing files in your project's watched directories may not \
         trigger a rebuild until you restart `zfb dev`.\n  Common causes: a \
         stalled fseventsd (macOS — try `sudo killall fseventsd`), a \
         Dropbox/OneDrive/iCloud-synced project directory intercepting file \
         events, or antivirus/EDR software hooking filesystem calls.\n  {remedy}"
    )
}

/// Render a coded build diagnostic with the shared `zfb warn:` convention.
/// Sink ownership and report persistence belong to the command (#3729).
#[allow(dead_code)] // Shared entry point for the following sink integration.
pub fn build_diagnostic(diagnostic: &zfb_types::build_diagnostics::BuildDiagnostic) {
    zfb_types::build_diagnostic_sink::emit(diagnostic.clone());
}

/// Print an informational status message to `stdout`.
///
/// Output: `info <msg>` with the `info` label rendered in cyan when colours
/// are supported. Empty messages are rendered as just the prefix.
pub fn info(msg: impl AsRef<str>) {
    println!("{}", fmt_info(msg.as_ref()));
}

/// [`info`], but only with `--verbose`: internal progress that a user does
/// not need to see on every run.
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub fn detail(msg: impl AsRef<str>) {
    if verbose() {
        info(msg);
    }
}

/// Print a success message to `stdout`, prefixed with a green `✓`.
pub fn success(msg: impl AsRef<str>) {
    println!("{}", fmt_success(msg.as_ref()));
}

/// Print a warning message to `stderr`, prefixed with a yellow `⚠`.
pub fn warn(msg: impl AsRef<str>) {
    eprintln!("{}", fmt_warn(msg.as_ref()));
    PRINTED_WARNINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

static PRINTED_WARNINGS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Start counting the warnings a command prints, from zero. Covers
/// [`warn`] and coded diagnostics printed through the build sink.
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub fn reset_warning_count() {
    PRINTED_WARNINGS.store(0, std::sync::atomic::Ordering::Relaxed);
    zfb_types::build_diagnostic_sink::reset_printed_warnings();
}

/// Warnings printed since the last [`reset_warning_count`].
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub fn warning_count() -> usize {
    PRINTED_WARNINGS.load(std::sync::atomic::Ordering::Relaxed)
        + zfb_types::build_diagnostic_sink::printed_warnings()
}

/// Print an error message to `stderr`, prefixed with a red `✗`.
///
/// For full multi-line error chains, prefer [`format_error`] and pipe the
/// result through this helper or `eprintln!`.
pub fn error(msg: impl AsRef<str>) {
    eprintln!("{}", fmt_error(msg.as_ref()));
}

/// Print a "ready" notification announcing a server URL, e.g. for `zfb dev`.
///
/// Output style: `→ ready on <url>` with the arrow in green and the URL in
/// bold when colours are supported.
///
/// This helper is intentionally kept for callers that already know the exact
/// final URL (e.g. `zfb preview`, which hardcodes `localhost` and has no
/// `--host` flag — preview is intentionally untouched by the unspecified-host
/// banner logic because preview cannot bind to unspecified hosts today; the
/// helper below (`ready_with_interfaces`) is structured so a future preview
/// `--host` flag can adopt it with no change to this function).
// Kept for `zfb preview` and future `--host` adoption; currently only called from tests.
#[allow(dead_code)]
pub fn ready(url: &str) {
    println!("{}", fmt_ready(url));
}

/// Format a multi-line "ready" banner for the unspecified-host case.
///
/// Pure formatter: accepts a precomputed `network_urls` slice so the rendering
/// logic can be unit-tested without any OS-level interface enumeration.
///
/// Output shape (following Vite's convention):
/// ```text
/// → ready
///   Local:    http://localhost:PORT/
///   Network:  http://192.168.x.x:PORT/
///             http://10.x.x.x:PORT/
/// ```
fn fmt_ready_multi(scheme: &str, port: u16, network_urls: &[String]) -> String {
    let arrow = "→".if_supports_color(Stream::Stdout, |t| t.green().to_string());
    let local_url = format!("{}://localhost:{}/", scheme, port);
    let local_styled = local_url.if_supports_color(Stream::Stdout, |t| t.bold().to_string());
    let mut out = format!("{} ready\n", arrow);
    out.push_str(&format!("  Local:    {}\n", local_styled));
    if network_urls.is_empty() {
        out.push_str("  Network:  (none)\n");
    } else {
        for (i, url) in network_urls.iter().enumerate() {
            let url_styled = url.if_supports_color(Stream::Stdout, |t| t.bold().to_string());
            if i == 0 {
                out.push_str(&format!("  Network:  {}\n", url_styled));
            } else {
                out.push_str(&format!("            {}\n", url_styled));
            }
        }
    }
    out
}

/// Return `true` when `host` represents an unspecified (bind-all) address.
///
/// Handles `0.0.0.0`, `::`, and the URL-bracketed form `[::]`.
fn host_is_unspecified(host: &str) -> bool {
    // Strip URL brackets from IPv6 addresses (e.g. `[::]` → `::`).
    let stripped = host.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
    let addr_str = stripped.unwrap_or(host);
    addr_str
        .parse::<IpAddr>()
        .map(|ip| ip.is_unspecified())
        .unwrap_or(false)
}

/// Print a "ready" banner for `zfb dev`, choosing single-line or multi-line
/// output depending on whether the bound host is an unspecified address.
///
/// - When `host` is `localhost`, `127.0.0.1`, or any other specific address,
///   this falls through to the same `→ ready on <url>` single-line shape as
///   `ready()`, so existing UX is unchanged.
/// - When `host` is `0.0.0.0` or `::` (bind-all), non-loopback IPv4 interfaces
///   are enumerated from the OS and printed as `Network:` entries alongside a
///   `Local: http://localhost:PORT/` entry (following Vite's convention).
pub fn ready_with_interfaces(scheme: &str, host: &str, port: u16) {
    ready_with_interfaces_after(scheme, host, port, None);
}

/// [`ready_with_interfaces`] with the startup time appended to the ready
/// line (`→ ready on <url> (0.4s)`), separated from the URL by a space so
/// callers that read the URL up to whitespace still find it.
pub fn ready_with_interfaces_after(
    scheme: &str,
    host: &str,
    port: u16,
    elapsed: Option<std::time::Duration>,
) {
    let suffix = elapsed.map(fmt_elapsed_suffix).unwrap_or_default();
    if host_is_unspecified(host) {
        let network_urls = collect_network_urls(scheme, port);
        let banner = fmt_ready_multi(scheme, port, &network_urls);
        match banner.split_once('\n') {
            Some((first, rest)) => print!("{first}{suffix}\n{rest}"),
            None => print!("{banner}"),
        }
    } else {
        println!(
            "{}{suffix}",
            fmt_ready(&format!("{}://{}:{}", scheme, host, port))
        );
    }
}

fn fmt_elapsed_suffix(elapsed: std::time::Duration) -> String {
    format!(" ({:.1}s)", elapsed.as_secs_f64())
}

/// Enumerate non-loopback IPv4 interfaces and build a URL for each.
fn collect_network_urls(scheme: &str, port: u16) -> Vec<String> {
    match local_ip_address::list_afinet_netifas() {
        Ok(interfaces) => interfaces
            .into_iter()
            .filter_map(|(_name, ip)| {
                // IPv4-only for now — IPv6 URL form requires bracketing
                // (`http://[fe80::1]:PORT/`) which adds surface area; IPv4
                // covers the common LAN/VPN use-case Vite targets.
                if let IpAddr::V4(v4) = ip {
                    if !v4.is_loopback() {
                        return Some(format!("{}://{}:{}/", scheme, v4, port));
                    }
                }
                None
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Error formatting
// ---------------------------------------------------------------------------

/// Render an [`anyhow::Error`] as a multi-line, user-friendly block.
///
/// Output shape:
///
/// ```text
/// error: <top-level message>
///   caused by: <next>
///   caused by: <next>
///   at <file>:<line>          // only when a location hint is found
/// ```
///
/// The location hint is a best-effort heuristic: any chain entry whose text
/// contains a `path:line` token (e.g. `config.toml:12`) contributes the
/// first such token as a final `at` line. This mirrors the Epic 6 quality
/// bar of "tell users where to look" without imposing a specific error type.
pub fn format_error(err: &anyhow::Error) -> String {
    format_error_with(err, verbose())
}

fn format_error_with(err: &anyhow::Error, verbose: bool) -> String {
    // A diagnostic that points at the authored source replaces the chain:
    // the internal stage names in it ("renderer step failed", …) are only
    // shown with `--verbose`.
    if let Some(diag) = crate::diagnostics::diagnostic_for(err) {
        let mut out = crate::diagnostics::render_framed(&diag);
        if verbose {
            let header = format!("{}:{}:{}: {}", diag.file, diag.line, diag.col, diag.message);
            push_verbose_chain(&mut out, err, &[&header, &diag.message]);
        }
        return out;
    }
    // A failure without a location (a plugin's, #5196, or a plain report):
    // its headline, notes and help replace the chain, without a frame.
    if let Some(crate::diagnostics::PlainReport {
        headline,
        notes,
        help,
    }) = crate::diagnostics::plain_report(err)
    {
        let label = "error".if_supports_color(Stream::Stderr, |t| t.red().bold().to_string());
        let eq = "=".if_supports_color(Stream::Stderr, |t| t.cyan().to_string());
        let mut out = format!("{label}: {headline}\n");
        for note in &notes {
            for (i, line) in note.lines().enumerate() {
                if i == 0 {
                    out.push_str(&format!("  {eq} {line}\n"));
                } else {
                    out.push_str(&format!("    {line}\n"));
                }
            }
        }
        if let Some(help) = &help {
            let label = "help".if_supports_color(Stream::Stderr, |t| t.green().bold().to_string());
            out.push_str(&format!("  {eq} {label}: {help}\n"));
        }
        if verbose {
            push_verbose_chain(&mut out, err, &[&headline]);
        }
        return out;
    }

    let mut chain = err.chain();
    let head = match chain.next() {
        Some(e) => e,
        // anyhow guarantees at least one error in the chain, but be defensive.
        None => return String::from("error: <empty error chain>\n"),
    };
    let mut hidden_frames = false;
    let mut push_text = |out: &mut String, prefix: &str, text: &str| {
        for (i, line) in text.lines().enumerate() {
            if !verbose && is_internal_stack_frame(line) {
                hidden_frames = true;
                continue;
            }
            if i == 0 {
                out.push_str(prefix);
            }
            out.push_str(line);
            out.push('\n');
        }
    };
    let mut out = String::new();
    push_text(&mut out, "error: ", &head.to_string());
    for cause in chain {
        push_text(&mut out, "  caused by: ", &cause.to_string());
    }
    if let Some(hint) = location_hint(err) {
        out.push_str(&format!("  at {}\n", hint));
    }
    if hidden_frames {
        out.push_str("  (run with `zfb --verbose` to see the internal stack)\n");
    }
    out
}

/// `--verbose`: append every cause of `err` that the diagnostic above did
/// not already print.
fn push_verbose_chain(out: &mut String, err: &anyhow::Error, shown: &[&str]) {
    for cause in err.chain() {
        let msg = cause.to_string();
        if shown.contains(&msg.as_str()) {
            continue;
        }
        for (i, line) in msg.lines().enumerate() {
            out.push_str(if i == 0 { "  caused by: " } else { "    " });
            out.push_str(line);
            out.push('\n');
        }
    }
}

/// A JS stack frame inside zfb's own generated bundles or hosts
/// (`file:///zfb/bundle.mjs`, the plugin host, Node internals). Hidden
/// unless `--verbose` is set: they never point at the user's code.
fn is_internal_stack_frame(line: &str) -> bool {
    let trimmed = line.trim_start();
    if !trimmed.starts_with("at ") {
        return false;
    }
    trimmed.contains("file:///zfb/")
        || trimmed.contains("file:///zfb-config-eval/")
        || trimmed.contains("plugin-host.mjs")
        || trimmed.contains("(node:")
        || trimmed.starts_with("at node:")
}

/// [`format_error`] as plain text for the dev server's error page: no ANSI
/// colour, and the project root removed so the browser never sees a local
/// absolute path.
pub(crate) fn format_error_for_page(err: &anyhow::Error, project_root: &std::path::Path) -> String {
    let mut text = strip_ansi(&format_error(err));
    let mut roots = vec![project_root.to_path_buf()];
    if let Ok(canonical) = project_root.canonicalize() {
        roots.push(canonical);
    }
    for root in roots {
        let root = root.to_string_lossy().into_owned();
        if root.is_empty() || root == "/" {
            continue;
        }
        for sep in ["/", "\\"] {
            text = text.replace(&format!("{root}{sep}"), "");
        }
        text = text.replace(&root, ".");
    }
    text
}

/// Strip ANSI escape sequences (CSI ... m).
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next(); // consume '['
            for inner in chars.by_ref() {
                if inner == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

static VERBOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Enable internal detail (stage names, generated stack frames) in error
/// output. Set once from the global `--verbose` flag.
pub fn set_verbose(on: bool) {
    VERBOSE.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `--verbose` was passed.
pub fn verbose() -> bool {
    VERBOSE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Walk the error chain searching for the first `path:line` looking token.
///
/// Heuristic: split each chain entry's `Display` form on whitespace and
/// surrounding punctuation, then accept a token only when:
///
/// 1. It contains exactly one trailing `:<digits>` segment.
/// 2. The left-hand side looks like a file path — i.e. it contains a `/`
///    or `\` separator, **or** it ends with a file-extension-like component
///    (a `.` followed by 1–8 ASCII alphanumeric characters with at least
///    one letter, e.g. `.toml`, `.rs`).
/// 3. The token does **not** contain `://` (filters out URLs such as
///    `http://localhost:8080`).
///
/// This intentionally rejects host-port pairs (`localhost:8080`),
/// IP-port pairs (`127.0.0.1:8080`), and IPv6 forms (`[::1]:8080`) so that
/// run-time error messages mentioning addresses are not mis-rendered as
/// source locations.
fn location_hint(err: &anyhow::Error) -> Option<String> {
    for cause in err.chain() {
        let text = cause.to_string();
        for raw in text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';')) {
            let token = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '.'));
            if token.contains("://") {
                continue;
            }
            let Some((path, line)) = token.rsplit_once(':') else {
                continue;
            };
            if path.is_empty() {
                continue;
            }
            if line.parse::<u32>().is_err() {
                continue;
            }
            if !looks_like_file_path(path) {
                continue;
            }
            return Some(format!("{}:{}", path, line));
        }
    }
    None
}

/// Decide whether `path` plausibly refers to a file rather than a network
/// host or numeric address. See [`location_hint`] for the full heuristic.
fn looks_like_file_path(path: &str) -> bool {
    if path.contains('/') || path.contains('\\') {
        return true;
    }
    // Last `.`-separated segment must look like a file extension:
    // 1–8 ASCII alphanumerics with at least one letter.
    let Some(ext) = path.rsplit('.').next() else {
        return false;
    };
    if ext.is_empty() || ext == path {
        // No `.` in the token — not a filename-with-extension.
        return false;
    }
    if ext.len() > 8 {
        return false;
    }
    ext.chars().all(|c| c.is_ascii_alphanumeric()) && ext.chars().any(|c| c.is_ascii_alphabetic())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `owo_colors::set_override` / `unset_override` are process-wide globals, so
/// tests that toggle them race under the parallel test harness (zfb#963).
/// Every override-touching test (here and in `crate::diagnostics`) takes this
/// lock for its whole body before the first toggle.
#[cfg(test)]
pub(crate) mod color_override_lock {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    static LOCK: Mutex<()> = Mutex::new(());

    pub(crate) fn lock() -> MutexGuard<'static, ()> {
        // A test that panicked while holding the lock poisons it; the global
        // override state is still consistent enough for the next test (each
        // test sets it explicitly first), so recover instead of cascading.
        LOCK.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{anyhow, Context};
    use std::time::Duration;

    #[test]
    fn format_error_for_page_removes_the_project_root_and_colour() {
        let root = tempfile::tempdir().unwrap();
        let abs = root.path().join("pages/a.tsx");
        let err = anyhow!(
            "\u{1b}[31mboom\u{1b}[0m at {}:3:9 (root {})",
            abs.display(),
            root.path().display()
        );
        let text = format_error_for_page(&err, root.path());
        assert!(text.contains("boom at pages/a.tsx:3:9 (root .)"), "{text}");
        assert!(!text.contains(&*root.path().to_string_lossy()), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");
    }

    #[test]
    fn format_error_renders_caused_by_chain() {
        let err: anyhow::Error = Err::<(), _>(anyhow!("disk read failure"))
            .context("loading frontmatter")
            .context("rendering page")
            .unwrap_err();

        let rendered = format_error(&err);
        assert!(
            rendered.starts_with("error: rendering page\n"),
            "got: {rendered}"
        );
        assert!(
            rendered.contains("  caused by: loading frontmatter\n"),
            "got: {rendered}"
        );
        assert!(
            rendered.contains("  caused by: disk read failure\n"),
            "got: {rendered}"
        );
    }

    #[test]
    fn format_error_renders_a_plain_report_once_with_its_help_last() {
        let err = anyhow::Error::new(crate::diagnostics::PlainReport {
            headline: "the output folder `src` holds files that zfb did not write".into(),
            notes: vec!["why it stopped".into()],
            help: Some("run with `--empty-outdir`".into()),
        })
        .context("outdir safety check failed");
        let rendered = format_error_with(&err, false);
        assert_eq!(
            rendered,
            "error: the output folder `src` holds files that zfb did not write\n  \
             = why it stopped\n  = help: run with `--empty-outdir`\n"
        );
    }

    #[test]
    fn format_error_surfaces_path_line_hint() {
        let err: anyhow::Error = Err::<(), _>(anyhow!("invalid value at config.toml:12"))
            .context("parsing zfb.toml")
            .unwrap_err();

        let rendered = format_error(&err);
        assert!(
            rendered.contains("  at config.toml:12\n"),
            "expected location hint in:\n{rendered}"
        );
    }

    #[test]
    fn format_error_does_not_treat_urls_as_locations() {
        let err: anyhow::Error = Err::<(), _>(anyhow!("connection refused: http://localhost:8080"))
            .context("starting dev server")
            .unwrap_err();

        let rendered = format_error(&err);
        assert!(
            !rendered.contains("  at "),
            "URL should not be surfaced as a location:\n{rendered}"
        );
    }

    #[test]
    fn format_error_does_not_treat_host_port_pairs_as_locations() {
        // localhost:8080 (no path separator, no extension), 127.0.0.1:8080
        // (numeric "extension"), and [::1]:8080 (IPv6 + port) must all be
        // ignored so we do not invent a phantom file location.
        for snippet in [
            "bind failed on localhost:8080",
            "address 127.0.0.1:8080 already in use",
            "ipv6 [::1]:8080 unreachable",
        ] {
            let err: anyhow::Error = Err::<(), _>(anyhow!("{snippet}"))
                .context("dev server")
                .unwrap_err();
            let rendered = format_error(&err);
            assert!(
                !rendered.contains("  at "),
                "snippet {snippet:?} produced a location line:\n{rendered}"
            );
        }
    }

    #[test]
    fn format_error_uses_framed_renderer_when_chain_carries_framed_error() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let diag = crate::diagnostics::Diagnostic::with_source(
            "posts/intro.md",
            2,
            8,
            "kaboom",
            "line 1\nline 2 has the bug\nline 3\n",
        );
        let err: anyhow::Error =
            anyhow::Error::new(crate::diagnostics::FramedError(diag)).context("rendering page");

        let rendered = format_error_with(&err, false);
        // Framed renderer used → starts with the framed header.
        assert!(rendered.starts_with("error: kaboom\n"), "got:\n{rendered}");
        assert!(
            rendered.contains(" --> posts/intro.md:2:8\n"),
            "got:\n{rendered}"
        );
        // The frame already says where to look, so internal stage names
        // from `.context(...)` are shown only with `--verbose`.
        assert!(
            !rendered.contains("rendering page"),
            "stage name hidden without --verbose, got:\n{rendered}",
        );
        let verbose = format_error_with(&err, true);
        assert!(
            verbose.contains("caused by: rendering page"),
            "expected context line with --verbose, got:\n{verbose}",
        );
    }

    #[test]
    fn format_error_omits_hint_when_no_location() {
        let err: anyhow::Error = Err::<(), _>(anyhow!("plain failure"))
            .context("higher-level context")
            .unwrap_err();

        let rendered = format_error(&err);
        assert!(
            !rendered.contains("  at "),
            "did not expect a location line in:\n{rendered}"
        );
    }

    #[test]
    fn status_helpers_do_not_panic_on_empty_strings() {
        // The public helpers print to stdout/stderr; we only need to confirm
        // they execute without panicking on empty input.
        info("");
        success("");
        warn("");
        error("");
        ready("");
    }

    #[test]
    fn fmt_watcher_liveness_timed_out_names_hot_reload_and_common_causes() {
        let text = fmt_watcher_liveness_timed_out(zfb_watcher::WatchBackend::Native);
        let lower = text.to_lowercase();
        assert!(text.contains("hot-reload"), "got: {text}");
        assert!(text.contains("restart `zfb dev`"), "got: {text}");
        assert!(lower.contains("fseventsd"), "got: {text}");
        assert!(lower.contains("dropbox"), "got: {text}");
        assert!(
            lower.contains("antivirus") || lower.contains("edr"),
            "got: {text}"
        );
        // The wording must stay generic — no hardcoded default watch-dir
        // list that would drift from a project's customized watch roots.
        assert!(
            lower.contains("watched directories"),
            "expected generic 'watched directories' phrasing, got: {text}"
        );
        assert!(
            !text.contains("pages/, content/"),
            "must not hardcode the default watch-dir list, got: {text}"
        );
        // Issue #2174 — on the native backend, the remedy line names the
        // poll-backend opt-out.
        assert!(
            text.contains("watchPollFallback: true"),
            "expected a remedy line naming watchPollFallback: true, got: {text}"
        );
    }

    /// Codex review finding (issue #2174): a session already running the
    /// poll backend must NOT be told to enable `watchPollFallback` — it
    /// already is — or the guidance is actively misleading.
    #[test]
    fn fmt_watcher_liveness_timed_out_does_not_recommend_poll_fallback_when_already_polling() {
        let text = fmt_watcher_liveness_timed_out(zfb_watcher::WatchBackend::Poll {
            interval: Duration::from_millis(500),
        });
        assert!(
            !text.contains("watchPollFallback: true"),
            "must not recommend enabling an already-active poll fallback, got: {text}"
        );
        assert!(
            text.contains("watchPollIntervalMs"),
            "poll-mode guidance should point at the interval knob instead, got: {text}"
        );
    }

    // -----------------------------------------------------------------------
    // Tests for the multi-line banner (issue #499 / #487)
    // -----------------------------------------------------------------------

    #[test]
    fn host_is_unspecified_recognises_all_ipv4() {
        assert!(host_is_unspecified("0.0.0.0"));
    }

    #[test]
    fn host_is_unspecified_recognises_ipv6_bare() {
        assert!(host_is_unspecified("::"));
    }

    #[test]
    fn host_is_unspecified_recognises_ipv6_bracketed() {
        assert!(host_is_unspecified("[::]"));
    }

    #[test]
    fn host_is_unspecified_returns_false_for_specific_hosts() {
        for h in ["localhost", "127.0.0.1", "192.168.1.1", "::1"] {
            assert!(
                !host_is_unspecified(h),
                "expected false for {:?}, got true",
                h
            );
        }
    }

    /// fmt_ready_multi with a mock network_urls slice — no real network state.
    #[test]
    fn fmt_ready_multi_renders_expected_shape() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let network_urls = vec![
            "http://192.168.1.10:3000/".to_string(),
            "http://10.0.0.5:3000/".to_string(),
        ];
        let rendered = fmt_ready_multi("http", 3000, &network_urls);
        let plain = strip_ansi(&rendered);

        assert!(plain.contains("→ ready\n"), "header missing: {plain:?}");
        assert!(
            plain.contains("  Local:    http://localhost:3000/\n"),
            "local URL missing: {plain:?}"
        );
        assert!(
            plain.contains("  Network:  http://192.168.1.10:3000/\n"),
            "first network URL missing: {plain:?}"
        );
        assert!(
            plain.contains("            http://10.0.0.5:3000/\n"),
            "second network URL (continuation indent) missing: {plain:?}"
        );

        owo_colors::unset_override();
    }

    /// When network_urls is empty, the banner should still render gracefully.
    #[test]
    fn fmt_ready_multi_handles_no_network_interfaces() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let rendered = fmt_ready_multi("http", 8080, &[]);
        let plain = strip_ansi(&rendered);

        assert!(plain.contains("→ ready\n"), "header missing: {plain:?}");
        assert!(
            plain.contains("  Local:    http://localhost:8080/\n"),
            "local URL missing: {plain:?}"
        );
        assert!(
            plain.contains("  Network:  (none)\n"),
            "none placeholder missing: {plain:?}"
        );

        owo_colors::unset_override();
    }

    /// NO_COLOR suppression: owo-colors override=false means no ANSI in output.
    #[test]
    fn fmt_ready_multi_no_color_suppresses_ansi() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let network_urls = vec!["http://192.168.1.1:3000/".to_string()];
        let rendered = fmt_ready_multi("http", 3000, &network_urls);
        assert!(
            !rendered.contains('\u{1b}'),
            "expected no ANSI when colour override is off: {rendered:?}"
        );
        owo_colors::unset_override();
    }

    /// With colour override on, ANSI escapes must be present.
    #[test]
    fn fmt_ready_multi_with_color_emits_ansi() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(true);
        let network_urls = vec!["http://192.168.1.1:3000/".to_string()];
        let rendered = fmt_ready_multi("http", 3000, &network_urls);
        assert!(
            rendered.contains('\u{1b}'),
            "expected ANSI when colour override is on: {rendered:?}"
        );
        owo_colors::unset_override();
    }

    #[test]
    fn color_override_toggle_controls_ansi_output() {
        // owo-colors exposes a process-wide override. We toggle it explicitly
        // to verify the formatting helpers honour it (which is the same code
        // path consulted when NO_COLOR is set in the environment).
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(true);
        let coloured = fmt_info("hello");
        assert!(
            coloured.contains('\u{1b}'),
            "expected ANSI escape when colour override is enabled, got: {coloured:?}"
        );

        owo_colors::set_override(false);
        let plain = fmt_info("hello");
        assert!(
            !plain.contains('\u{1b}'),
            "expected no ANSI escape when colour override is disabled, got: {plain:?}"
        );
        assert_eq!(plain, "info hello");

        // Restore default behaviour for any subsequent tests.
        owo_colors::unset_override();
    }
}
