//! CLI argument parsing for the `zfb` binary.
//!
//! The top-level [`Cli`] type holds the parsed clap state. Each subcommand
//! variant in [`Command`] wraps a dedicated `*Args` struct so that command
//! modules in `crate::commands` can take a single `&FooArgs` parameter rather
//! than a long parameter list. Keep these struct shapes stable — adding
//! fields is fine, but renaming or removing fields is a contract break for
//! each `commands/<name>.rs` handler.

use std::path::PathBuf;
use std::sync::OnceLock;

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use zfb_bundler::BACKEND_IDENTITY;

/// The detailed version report shown by `zfb --version`.
///
/// Keep the short `version` value on [`Cli`] unchanged: clap renders it for
/// `-V`, while this report adds the identity of the native bundler backend
/// compiled into the executable.
fn long_version() -> &'static str {
    // clap's `Str` stores a static string, so build this report once and keep
    // it for the process lifetime instead of allocating on every command.
    static REPORT: OnceLock<String> = OnceLock::new();
    REPORT
        .get_or_init(|| {
            let release_version =
                option_env!("ZFB_RELEASE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
            format!("{release_version}\nembedded bundler: {BACKEND_IDENTITY}")
        })
        .as_str()
}
/// Top-level CLI for the `zfb` binary.
#[derive(Debug, Parser)]
// ZFB_RELEASE_VERSION is set by the release CI (= packages/zfb/package.json version).
// Local builds without the env var fall back to CARGO_PKG_VERSION (0.0.0 placeholder).
#[command(
    name = "zfb",
    bin_name = "zfb",
    version = option_env!("ZFB_RELEASE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
    long_version = long_version(),
    about = "zudo-front-builder"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Show internal detail in error output: build stage names and stack
    /// frames inside zfb's generated code.
    #[arg(long, global = true)]
    pub verbose: bool,
}

/// Subcommand dispatch. Each variant carries its own argument struct so that
/// command implementations stay decoupled from clap.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Scaffold a new project from a template.
    New(NewArgs),
    /// Run the local development server.
    Dev(DevArgs),
    /// Build the project for production.
    Build(BuildArgs),
    /// Compile a CSS entrypoint without building or rendering the site.
    Css(CssArgs),
    /// Inspect and audit zudo-wind candidates.
    Wind(WindArgs),
    /// Preview a previously built project.
    Preview(PreviewArgs),
    /// Typecheck the project and validate content collections against
    /// their schemas. Equivalent in spirit to Astro's `astro check`.
    Check(CheckArgs),
}

/// Arguments for the nested `zfb wind` command family.
#[derive(Debug, Args)]
pub struct WindArgs {
    #[command(subcommand)]
    pub command: WindCommand,
}

/// Nested zudo-wind commands.
#[derive(Debug, Subcommand)]
pub enum WindCommand {
    /// Explain how one candidate is interpreted.
    Explain(WindExplainArgs),
    /// Audit candidate sources and utility conflicts.
    Audit(WindAuditArgs),
    /// Generate a package candidate manifest from its sources.
    Manifest(WindManifestArgs),
}

/// Arguments for `zfb wind explain`.
#[derive(Debug, Args)]
pub struct WindExplainArgs {
    /// Candidate class to explain. Put `--` first for a candidate that
    /// starts with a dash: `zfb wind explain -- -mt-4`.
    #[arg(required_unless_present = "stdin", conflicts_with = "stdin")]
    pub candidate: Option<String>,

    /// Read candidates from stdin, one per nonempty line, in order.
    #[arg(long)]
    pub stdin: bool,

    /// Print a versioned JSON document instead of text.
    #[arg(long)]
    pub json: bool,

    /// Project root used for config discovery and source paths. Defaults to
    /// the --config file's directory, else the current directory.
    #[arg(long)]
    pub project_root: Option<PathBuf>,

    /// zfb config file to load instead of discovering one in the project
    /// root. Its directory anchors config-relative references.
    #[arg(long)]
    pub config: Option<PathBuf>,
}

/// Arguments for `zfb wind manifest`.
#[derive(Debug, Args)]
pub struct WindManifestArgs {
    /// Producer id written into the manifest; consumers declare the file
    /// under this key in `wind.manifests`.
    #[arg(long)]
    pub producer: String,

    /// Manifest file to write. Relative paths are resolved from the current directory.
    #[arg(long)]
    pub output: PathBuf,

    /// Explicit zudo-wind source root or glob, relative to the project root. Repeatable.
    #[arg(long)]
    pub source: Vec<String>,

    /// Omit the five default content roots; explicit --source values remain active.
    #[arg(long)]
    pub no_auto_source: bool,

    /// Project root used for config discovery and source paths. Defaults to
    /// the --config file's directory, else the current directory.
    #[arg(long)]
    pub project_root: Option<PathBuf>,

    /// zfb config file to load instead of discovering one in the project
    /// root. Its directory anchors config-relative references.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Print a versioned JSON report instead of text.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `zfb wind audit`.
#[derive(Debug, Args)]
pub struct WindAuditArgs {
    /// Project root used for config discovery and source paths. Defaults to
    /// the --config file's directory, else the current directory.
    #[arg(long)]
    pub project_root: Option<PathBuf>,

    /// zfb config file to load instead of discovering one in the project
    /// root. Its directory anchors config-relative references.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Fail when diagnostics meet this severity threshold.
    #[arg(long, value_enum)]
    pub fail_on: Option<WindAuditFailOn>,

    /// Source plan to audit: the `zfb css` roots, or the full build/dev
    /// discovery including package routes, mirrors, and plugin modules.
    #[arg(long, value_enum, default_value_t = WindAuditPlan::Standalone)]
    pub plan: WindAuditPlan,

    /// Print a versioned JSON document on stdout instead of text.
    #[arg(long)]
    pub json: bool,

    /// Show diagnostics at or above this severity. Display only: the exit
    /// status still follows the complete report and --fail-on.
    #[arg(long, value_enum)]
    pub severity: Option<WindAuditSeverity>,

    /// Summarize repeated candidates in the text report. Ignored with --json.
    #[arg(long)]
    pub group: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum WindAuditSeverity {
    #[value(name = "auditInfo")]
    AuditInfo,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WindAuditFailOn {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WindAuditPlan {
    Standalone,
    Build,
}

/// Arguments for `zfb css`.
#[derive(Debug, Args)]
#[command(
    after_help = "The CSS command uses zudo-wind. A project with wind: false emits authored CSS and highlight styles only.\nAutomatic sources are limited to pages, components, layouts, content, and src under --project-root."
)]
pub struct CssArgs {
    /// CSS entrypoint. Relative paths are resolved from the current directory.
    #[arg(long, required = true)]
    pub input: PathBuf,

    /// Destination CSS file. Relative paths are resolved from the current directory.
    #[arg(long, required = true)]
    pub output: PathBuf,

    /// Project root used for config discovery and source-glob resolution.
    /// Defaults to the --config file's directory, else the current directory.
    #[arg(long)]
    pub project_root: Option<PathBuf>,

    /// zfb config file to load instead of discovering one in the project
    /// root. Its directory anchors config-relative references.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Explicit zudo-wind source root or glob, relative to the project root. Repeatable.
    #[arg(long)]
    pub source: Vec<String>,

    /// Omit the five default content roots; explicit --source values remain active.
    #[arg(long)]
    pub no_auto_source: bool,

    /// Override zfb.config's codeHighlight.mode for highlight CSS emission.
    #[arg(long, value_enum)]
    pub code_highlight_mode: Option<CssCodeHighlightMode>,

    /// Suppress zfb's built-in class-mode highlight stylesheet.
    #[arg(long)]
    pub no_default_highlight_styles: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CssCodeHighlightMode {
    Class,
    Inline,
}

/// Arguments for `zfb new`.
#[derive(Debug, Args)]
pub struct NewArgs {
    /// Name of the new project (used as the destination directory).
    pub name: String,

    /// Template to scaffold from: basic-blog (default), cloudflare, or node-free.
    /// The node-free template needs no Node.js, pnpm, or package installation.
    #[arg(long, default_value = "basic-blog")]
    pub template: String,

    /// Do not install dependencies. Without this flag, zfb new installs them
    /// with the package manager that started it (npm, pnpm, yarn or bun), or
    /// with pnpm, then npm, when run directly.
    #[arg(long)]
    pub no_install: bool,
}

pub(crate) const DEV_ENV_HELP: &str = "Environment variables:
  ZFB_DEV_EAGER=1          Disable lazy dev rendering: render every route at
                           boot and re-render every affected route on each
                           file change.
  ZFB_LAZY_DEV_RENDER=0|1  Precise override of the lazy dev-render switch
                           (1|true forces lazy, 0|false forces eager). Takes
                           precedence over ZFB_DEV_EAGER when both are set.
  ZFB_DEV_BOOT_LAZY=cold   Default. Serve at once and render each route on its
                           first request. Until then a route serves the dev
                           404 page (with livereload), or the possibly stale
                           bytes of a dist/ left by an earlier build.
  ZFB_DEV_BOOT_LAZY=1      Serve a valid prebuilt dist/ at once and render each
                           route on its first request. Without a servable
                           dist/ it warns and renders every route at boot.
  ZFB_DEV_BOOT_LAZY=0      Render every route at boot.
  ZFB_DEV_DEFER_BUNDLE=0   Build the renderer before the server listens, so
                           SSR routes do not serve the dev 404 page while it
                           builds, at the cost of a slower first response.
                           Deferred by default while boot-lazy is active.";

/// Arguments for `zfb dev`.
///
/// `host` and `port` are intentionally `Option<_>` (no clap `default_value`)
/// so the command body can layer "CLI > config > built-in default" cleanly.
/// Adding a clap default would erase the distinction between "user passed
/// --port 8080" and "user accepted the default 3000".
#[derive(Debug, Args)]
#[command(after_help = DEV_ENV_HELP)]
pub struct DevArgs {
    #[command(flatten)]
    pub scratch: ScratchDirArg,

    #[command(flatten)]
    pub define: DefineArgs,

    /// Port to bind the dev server to. Falls back to `port` from
    /// `zfb.config.*`, then to `3000`.
    #[arg(long)]
    pub port: Option<u16>,

    /// Host interface to bind the dev server to. Falls back to `host`
    /// from `zfb.config.*`, then to `localhost`. Bare `--host` (no value)
    /// is a shortcut for `0.0.0.0` (expose to the LAN).
    #[arg(long, num_args = 0..=1, default_missing_value = "0.0.0.0")]
    pub host: Option<String>,
}

/// `--scratch-dir` flag shared by `dev`, `build`, `check`, and `preview`.
/// The `ZFB_SCRATCH_DIR` fallback is read in the resolver, not via a clap
/// `env` attribute (clap is built with `derive` only).
#[derive(Debug, Default, Args)]
pub struct ScratchDirArg {
    /// Use PATH for zfb's generated scratch artifacts instead of
    /// `<root>/.zfb-build` so concurrent commands in one checkout don't
    /// share state. Falls back to `ZFB_SCRATCH_DIR`.
    #[arg(long = "scratch-dir", value_name = "PATH")]
    pub scratch_dir: Option<PathBuf>,
}

/// Per-invocation `--define KEY=EXPR` bundler substitutions for `dev`,
/// `build`, and `check` (not `preview`, which bundles nothing).
#[derive(Debug, Default, Args)]
pub struct DefineArgs {
    /// Add a bundler define substitution, overriding `bundle.define` in the
    /// config per key. Repeatable; the last occurrence of a key wins.
    #[arg(
        long = "define",
        value_name = "KEY=EXPR",
        action = ArgAction::Append,
        value_parser = parse_define_override
    )]
    pub define: Vec<(String, String)>,
}

/// Parse one `--define` value, splitting on the first `=`.
pub fn parse_define_override(raw: &str) -> Result<(String, String), String> {
    let (key, expr) = raw
        .split_once('=')
        .ok_or_else(|| format!("invalid --define {raw:?}: expected KEY=EXPR"))?;
    if key.is_empty() {
        return Err(format!("invalid --define {raw:?}: key must not be empty"));
    }
    if expr.is_empty() {
        return Err(format!(
            "invalid --define {raw:?}: expression must not be empty"
        ));
    }
    if crate::config::RESERVED_DEFINE_KEYS.contains(&key) {
        return Err(format!(
            "--define key {key:?} is reserved by zfb's bundle mode and cannot be overridden"
        ));
    }
    Ok((key.to_string(), expr.to_string()))
}

/// Arguments for `zfb build`.
#[derive(Debug, Args)]
pub struct BuildArgs {
    /// Write versioned build diagnostics to this JSON file.
    #[arg(long = "warnings-json")]
    pub warnings_json: Option<PathBuf>,

    #[command(flatten)]
    pub scratch: ScratchDirArg,

    #[command(flatten)]
    pub define: DefineArgs,

    /// Output directory for the production build. Falls back to `outDir`
    /// from `zfb.config.*`, then to `dist`.
    #[arg(long)]
    pub outdir: Option<PathBuf>,

    /// Allow emptying an output folder that holds files zfb has no record of
    /// writing. Without it, `zfb build` stops instead of deleting them. The
    /// default `dist` is always emptied.
    #[arg(long = "empty-outdir", action = ArgAction::SetTrue)]
    pub empty_outdir: bool,

    /// Enable production HTML minification for this build.
    #[arg(
        long = "minify-html",
        action = ArgAction::SetTrue,
        conflicts_with = "no_minify_html"
    )]
    minify_html: bool,

    /// Disable production HTML minification for this build.
    #[arg(
        long = "no-minify-html",
        action = ArgAction::SetTrue,
        conflicts_with = "minify_html"
    )]
    no_minify_html: bool,

    /// Fail the build (non-zero exit) when broken links are found.
    ///
    /// Force-enables link validation with its default configuration when
    /// `markdown.features.link_validation` is otherwise unset, so this flag
    /// always has an effect rather than silently doing nothing on a bare
    /// project.
    #[arg(
        long = "strict-broken",
        action = ArgAction::SetTrue,
        conflicts_with = "no_strict_broken"
    )]
    strict_broken: bool,

    /// Do not fail the build on broken links, even if `strictBrokenLinks` is
    /// enabled in `zfb.config.*`.
    #[arg(
        long = "no-strict-broken",
        action = ArgAction::SetTrue,
        conflicts_with = "strict_broken"
    )]
    no_strict_broken: bool,

    /// Fail the build (non-zero exit) when the compiled JSX of a
    /// content-collection `.md`/`.mdx` entry does not parse. Off by default:
    /// zfb warns, and preparing that entry fails with `prepare-failed`,
    /// unless this (or the config `strictContentBridge` field) is enabled.
    #[arg(
        long = "strict-content-bridge",
        action = ArgAction::SetTrue,
        conflicts_with = "no_strict_content_bridge"
    )]
    strict_content_bridge: bool,

    /// Do not fail the build on an unparseable content entry, even if
    /// `strictContentBridge` is enabled in `zfb.config.*`.
    #[arg(
        long = "no-strict-content-bridge",
        action = ArgAction::SetTrue,
        conflicts_with = "strict_content_bridge"
    )]
    no_strict_content_bridge: bool,

    /// Fail the build when the bundler resolves a plain `.css` import from a
    /// JavaScript/TypeScript module, because those bytes are not emitted.
    #[arg(
        long = "strict-plain-css-imports",
        action = ArgAction::SetTrue,
        conflicts_with = "no_strict_plain_css_imports"
    )]
    strict_plain_css_imports: bool,

    /// Continue with warnings for dropped plain CSS imports, even if
    /// `strictPlainCssImports` is enabled in `zfb.config.*`.
    #[arg(
        long = "no-strict-plain-css-imports",
        action = ArgAction::SetTrue,
        conflicts_with = "strict_plain_css_imports"
    )]
    no_strict_plain_css_imports: bool,

    /// Write a JSON render artifact for every markdown/MDX-backed HTML
    /// route whose page renders exactly one top-level content region. See
    /// the config `emitRenderArtifacts` field for the full contract.
    #[arg(
        long = "emit-render-artifacts",
        action = ArgAction::SetTrue,
        conflicts_with = "no_emit_render_artifacts"
    )]
    emit_render_artifacts: bool,

    /// Do not write render artifacts for this build, even if
    /// `emitRenderArtifacts` is enabled in `zfb.config.*`.
    #[arg(
        long = "no-emit-render-artifacts",
        action = ArgAction::SetTrue,
        conflicts_with = "emit_render_artifacts"
    )]
    no_emit_render_artifacts: bool,

    /// After a successful build, print to stderr how long each build phase
    /// took and how long each plugin spent in each of its hooks.
    #[arg(long)]
    pub timing: bool,
}

impl BuildArgs {
    /// The user-facing HTML-minification CLI state.
    ///
    /// Kept as a tri-state so command orchestration can layer
    /// "explicit CLI > config/preset > default" without treating an omitted
    /// flag as an explicit `false`.
    pub fn minify_html(&self) -> BuildMinifyHtml {
        match (self.minify_html, self.no_minify_html) {
            (true, false) => BuildMinifyHtml::Enabled,
            (false, true) => BuildMinifyHtml::Disabled,
            (false, false) => BuildMinifyHtml::Unspecified,
            // clap rejects this via `conflicts_with`; keep the branch
            // deterministic for direct struct construction in tests.
            (true, true) => BuildMinifyHtml::Disabled,
        }
    }

    /// The user-facing strict-broken-links CLI state.
    ///
    /// Kept as a tri-state so command orchestration can layer
    /// "explicit CLI > config `strictBrokenLinks` > default false" without
    /// treating an omitted flag as an explicit `false`.
    pub fn strict_broken_links(&self) -> BuildStrictBrokenLinks {
        match (self.strict_broken, self.no_strict_broken) {
            (true, false) => BuildStrictBrokenLinks::Enabled,
            (false, true) => BuildStrictBrokenLinks::Disabled,
            (false, false) => BuildStrictBrokenLinks::Unspecified,
            // clap rejects this via `conflicts_with`; keep the branch
            // deterministic for direct struct construction in tests.
            (true, true) => BuildStrictBrokenLinks::Disabled,
        }
    }

    /// The user-facing strict-content-bridge CLI state.
    ///
    /// Kept as a tri-state so command orchestration can layer
    /// "explicit CLI > config `strictContentBridge` > default false"
    /// without treating an omitted flag as an explicit `false`.
    pub fn strict_content_bridge(&self) -> BuildStrictContentBridge {
        match (self.strict_content_bridge, self.no_strict_content_bridge) {
            (true, false) => BuildStrictContentBridge::Enabled,
            (false, true) => BuildStrictContentBridge::Disabled,
            (false, false) => BuildStrictContentBridge::Unspecified,
            // clap rejects this via `conflicts_with`; keep the branch
            // deterministic for direct struct construction in tests.
            (true, true) => BuildStrictContentBridge::Disabled,
        }
    }

    /// The user-facing strict-plain-CSS-imports CLI state.
    pub fn strict_plain_css_imports(&self) -> BuildStrictPlainCssImports {
        match (
            self.strict_plain_css_imports,
            self.no_strict_plain_css_imports,
        ) {
            (true, false) => BuildStrictPlainCssImports::Enabled,
            (false, true) => BuildStrictPlainCssImports::Disabled,
            (false, false) => BuildStrictPlainCssImports::Unspecified,
            (true, true) => BuildStrictPlainCssImports::Disabled,
        }
    }

    /// The user-facing emit-render-artifacts CLI state.
    ///
    /// Kept as a tri-state so command orchestration can layer
    /// "explicit CLI > config `emitRenderArtifacts` > default false"
    /// without treating an omitted flag as an explicit `false`.
    pub fn emit_render_artifacts(&self) -> BuildEmitRenderArtifacts {
        match (self.emit_render_artifacts, self.no_emit_render_artifacts) {
            (true, false) => BuildEmitRenderArtifacts::Enabled,
            (false, true) => BuildEmitRenderArtifacts::Disabled,
            (false, false) => BuildEmitRenderArtifacts::Unspecified,
            // clap rejects this via `conflicts_with`; keep the branch
            // deterministic for direct struct construction in tests.
            (true, true) => BuildEmitRenderArtifacts::Disabled,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildMinifyHtml {
    Unspecified,
    Enabled,
    Disabled,
}

impl BuildMinifyHtml {
    pub fn as_option(self) -> Option<bool> {
        match self {
            Self::Unspecified => None,
            Self::Enabled => Some(true),
            Self::Disabled => Some(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildStrictBrokenLinks {
    Unspecified,
    Enabled,
    Disabled,
}

impl BuildStrictBrokenLinks {
    pub fn as_option(self) -> Option<bool> {
        match self {
            Self::Unspecified => None,
            Self::Enabled => Some(true),
            Self::Disabled => Some(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildStrictContentBridge {
    Unspecified,
    Enabled,
    Disabled,
}

impl BuildStrictContentBridge {
    pub fn as_option(self) -> Option<bool> {
        match self {
            Self::Unspecified => None,
            Self::Enabled => Some(true),
            Self::Disabled => Some(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildStrictPlainCssImports {
    Unspecified,
    Enabled,
    Disabled,
}

impl BuildStrictPlainCssImports {
    pub fn as_option(self) -> Option<bool> {
        match self {
            Self::Unspecified => None,
            Self::Enabled => Some(true),
            Self::Disabled => Some(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildEmitRenderArtifacts {
    Unspecified,
    Enabled,
    Disabled,
}

impl BuildEmitRenderArtifacts {
    pub fn as_option(self) -> Option<bool> {
        match self {
            Self::Unspecified => None,
            Self::Enabled => Some(true),
            Self::Disabled => Some(false),
        }
    }
}

/// Arguments for `zfb preview`.
///
/// `port`, `host`, and `outdir` are `Option<_>` for the same reason as the
/// `DevArgs` fields — see the doc-comment there — so the command body can
/// layer "CLI > config > built-in default" cleanly.
#[derive(Debug, Args)]
pub struct PreviewArgs {
    #[command(flatten)]
    pub scratch: ScratchDirArg,

    /// Port to bind the preview server to. Falls back to `port` from
    /// `zfb.config.*`, then to `4321`.
    #[arg(long)]
    pub port: Option<u16>,

    /// Host interface to bind the preview server to. Falls back to `host`
    /// from `zfb.config.*`, then to `localhost`. Pass `0.0.0.0` to expose
    /// the built site to other devices on the LAN — or just bare `--host`
    /// (no value), a shortcut for the same `0.0.0.0`.
    #[arg(long, num_args = 0..=1, default_missing_value = "0.0.0.0")]
    pub host: Option<String>,

    /// Directory to serve the previously built artifacts from. Falls back to
    /// `outDir` from `zfb.config.*`, then to `dist`. Ignored when an
    /// adapter is configured.
    #[arg(long)]
    pub outdir: Option<PathBuf>,
}

/// Arguments for `zfb check`.
///
/// Two failure modes:
///
/// 1. TypeScript errors — `tsc --noEmit` is invoked as a subprocess on
///    the project. Anything tsc would flag in normal CI.
/// 2. Content collection schema violations — every entry's frontmatter
///    is validated against the JSON Schema declared in
///    `zfb.config.json`'s `collections[].schema` field (when present).
///
/// Either failure mode produces a non-zero exit. `--skip-tsc` is
/// useful when the project hasn't installed TypeScript yet (or for
/// schema-only CI lanes).
#[derive(Debug, Args)]
pub struct CheckArgs {
    #[command(flatten)]
    pub scratch: ScratchDirArg,

    #[command(flatten)]
    pub define: DefineArgs,

    /// Skip the `tsc --noEmit` subprocess. Schema validation still runs.
    /// Useful when the project has no TypeScript dependency installed
    /// yet but still wants schema enforcement in CI.
    #[arg(long)]
    pub skip_tsc: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every visible long flag of every subcommand appears, as `--flag`, in
    /// that command's section of the CLI reference (English and Japanese).
    /// A nested command without a section of its own (`zfb wind audit`) uses
    /// its parent's. Global flags (`--verbose`) need one mention anywhere;
    /// `--help` and `--version` come from clap and are not checked. Hidden
    /// flags are not user-facing and are skipped.
    #[test]
    fn every_cli_flag_is_in_the_cli_reference() {
        use clap::CommandFactory;
        let mut root = Cli::command();
        root.build();
        let docs = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/src/content");
        for page in ["docs/api/cli.mdx", "docs-ja/api/cli.mdx"] {
            let text = std::fs::read_to_string(format!("{docs}/{page}")).unwrap();
            let section = |path: &[String]| -> Option<&str> {
                let heading = format!("\n## `zfb {}`\n", path.join(" "));
                let start = text.find(&heading)? + heading.len();
                let end = text[start..]
                    .find("\n## ")
                    .map_or(text.len(), |i| start + i);
                Some(&text[start..end])
            };
            let mut missing = Vec::new();
            for global in root.get_arguments().filter(|a| a.is_global_set()) {
                let flag = format!("`--{}", global.get_long().unwrap());
                if !text.contains(&flag) {
                    missing.push(format!("{flag}` (global)"));
                }
            }
            // clap adds a `help` subcommand to every command that has some.
            let visible = |c: &&clap::Command| c.get_name() != "help" && !c.is_hide_set();
            let mut stack: Vec<(Vec<String>, &clap::Command)> = root
                .get_subcommands()
                .filter(visible)
                .map(|c| (vec![c.get_name().to_owned()], c))
                .collect();
            while let Some((path, command)) = stack.pop() {
                stack.extend(command.get_subcommands().filter(visible).map(|c| {
                    let mut child = path.clone();
                    child.push(c.get_name().to_owned());
                    (child, c)
                }));
                let body = (1..=path.len())
                    .rev()
                    .find_map(|n| section(&path[..n]))
                    .unwrap_or_else(|| panic!("{page}: no section for `zfb {}`", path.join(" ")));
                for arg in command.get_arguments() {
                    if arg.is_hide_set() || arg.is_global_set() {
                        continue;
                    }
                    let Some(long) = arg.get_long() else { continue };
                    if matches!(long, "help" | "version") {
                        continue;
                    }
                    let flag = format!("--{long}");
                    let mentioned = body.match_indices(&flag).any(|(i, _)| {
                        !body[i + flag.len()..]
                            .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-')
                    });
                    if !mentioned {
                        missing.push(format!("zfb {} {flag}", path.join(" ")));
                    }
                }
            }
            missing.sort();
            assert!(missing.is_empty(), "{page} lacks: {missing:#?}");
        }
    }

    #[test]
    fn define_override_parses_on_first_equals() {
        assert_eq!(parse_define_override("A=1"), Ok(("A".into(), "1".into())));
        assert_eq!(
            parse_define_override("A=a=b"),
            Ok(("A".into(), "a=b".into()))
        );
    }

    #[test]
    fn define_override_rejects_malformed_and_reserved() {
        assert!(parse_define_override("A").is_err());
        assert!(parse_define_override("=1").is_err());
        assert!(parse_define_override("A=").is_err());
        for key in crate::config::RESERVED_DEFINE_KEYS {
            let err = parse_define_override(&format!("{key}=1")).unwrap_err();
            assert!(err.contains("reserved"), "{err}");
        }
    }

    #[test]
    fn define_flag_is_accepted_by_dev_build_check_but_not_preview() {
        let ok =
            |sub: &str| Cli::try_parse_from(["zfb", sub, "--define", "A=1", "--define", "B=2"]);
        for sub in ["dev", "build", "check"] {
            let cli = ok(sub).unwrap_or_else(|e| panic!("{sub}: {e}"));
            let got = match cli.command {
                Command::Dev(a) => a.define.define,
                Command::Build(a) => a.define.define,
                Command::Check(a) => a.define.define,
                other => panic!("unexpected {other:?}"),
            };
            assert_eq!(
                got,
                vec![("A".into(), "1".into()), ("B".into(), "2".into())]
            );
        }
        assert!(ok("preview").is_err());
        assert!(Cli::try_parse_from(["zfb", "check", "--define", "A"]).is_err());
        assert!(
            Cli::try_parse_from(["zfb", "check", "--define", "process.env.NODE_ENV=1"]).is_err()
        );
    }

    fn dev_host(argv: &[&str]) -> Option<String> {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Dev(args) => args.host,
            other => panic!("expected dev subcommand, got {other:?}"),
        }
    }

    fn preview_host(argv: &[&str]) -> Option<String> {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Preview(args) => args.host,
            other => panic!("expected preview subcommand, got {other:?}"),
        }
    }

    fn build_outdir(argv: &[&str]) -> Option<PathBuf> {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Build(args) => args.outdir,
            other => panic!("expected build subcommand, got {other:?}"),
        }
    }

    fn preview_outdir(argv: &[&str]) -> Option<PathBuf> {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Preview(args) => args.outdir,
            other => panic!("expected preview subcommand, got {other:?}"),
        }
    }

    fn build_minify_html(argv: &[&str]) -> BuildMinifyHtml {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Build(args) => args.minify_html(),
            other => panic!("expected build subcommand, got {other:?}"),
        }
    }

    fn build_strict_broken_links(argv: &[&str]) -> BuildStrictBrokenLinks {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Build(args) => args.strict_broken_links(),
            other => panic!("expected build subcommand, got {other:?}"),
        }
    }

    fn build_strict_content_bridge(argv: &[&str]) -> BuildStrictContentBridge {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Build(args) => args.strict_content_bridge(),
            other => panic!("expected build subcommand, got {other:?}"),
        }
    }

    fn build_strict_plain_css_imports(argv: &[&str]) -> BuildStrictPlainCssImports {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Build(args) => args.strict_plain_css_imports(),
            other => panic!("expected build subcommand, got {other:?}"),
        }
    }

    fn build_emit_render_artifacts(argv: &[&str]) -> BuildEmitRenderArtifacts {
        match Cli::try_parse_from(argv).expect("parse").command {
            Command::Build(args) => args.emit_render_artifacts(),
            other => panic!("expected build subcommand, got {other:?}"),
        }
    }

    // Absent `--host` must stay `None` so the command body's
    // "CLI > config > built-in default" layering still kicks in.
    #[test]
    fn dev_host_absent_is_none() {
        assert_eq!(dev_host(&["zfb", "dev"]), None);
    }

    // Bare `--host` is the Vite-style LAN shortcut → `0.0.0.0`.
    #[test]
    fn dev_host_bare_defaults_to_all_interfaces() {
        assert_eq!(dev_host(&["zfb", "dev", "--host"]), Some("0.0.0.0".into()));
    }

    #[test]
    fn dev_host_explicit_value_is_preserved() {
        assert_eq!(
            dev_host(&["zfb", "dev", "--host", "1.2.3.4"]),
            Some("1.2.3.4".into())
        );
    }

    #[test]
    fn preview_host_absent_is_none() {
        assert_eq!(preview_host(&["zfb", "preview"]), None);
    }

    #[test]
    fn preview_host_bare_defaults_to_all_interfaces() {
        assert_eq!(
            preview_host(&["zfb", "preview", "--host"]),
            Some("0.0.0.0".into())
        );
    }

    #[test]
    fn preview_host_explicit_value_is_preserved() {
        assert_eq!(
            preview_host(&["zfb", "preview", "--host", "10.0.0.1"]),
            Some("10.0.0.1".into())
        );
    }

    #[test]
    fn build_outdir_absent_is_none() {
        assert_eq!(build_outdir(&["zfb", "build"]), None);
    }

    #[test]
    fn build_outdir_explicit_value_is_preserved() {
        assert_eq!(
            build_outdir(&["zfb", "build", "--outdir", "custom"]),
            Some(PathBuf::from("custom"))
        );
    }

    #[test]
    fn preview_outdir_absent_is_none() {
        assert_eq!(preview_outdir(&["zfb", "preview"]), None);
    }

    #[test]
    fn preview_outdir_explicit_value_is_preserved() {
        assert_eq!(
            preview_outdir(&["zfb", "preview", "--outdir", "custom"]),
            Some(PathBuf::from("custom"))
        );
    }

    #[test]
    fn build_minify_html_absent_is_unspecified() {
        assert_eq!(
            build_minify_html(&["zfb", "build"]),
            BuildMinifyHtml::Unspecified
        );
    }

    #[test]
    fn build_minify_html_flag_enables() {
        assert_eq!(
            build_minify_html(&["zfb", "build", "--minify-html"]),
            BuildMinifyHtml::Enabled
        );
    }

    #[test]
    fn build_no_minify_html_flag_disables() {
        assert_eq!(
            build_minify_html(&["zfb", "build", "--no-minify-html"]),
            BuildMinifyHtml::Disabled
        );
    }

    #[test]
    fn build_minify_html_flags_conflict() {
        let err = Cli::try_parse_from(["zfb", "build", "--minify-html", "--no-minify-html"])
            .expect_err("conflicting minify flags must be rejected");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn build_help_documents_html_minify_flags() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let build = cmd
            .find_subcommand_mut("build")
            .expect("build subcommand exists");
        let help = build.render_long_help().to_string();
        assert!(
            help.contains("--minify-html"),
            "build help must document --minify-html:\n{help}"
        );
        assert!(
            help.contains("--no-minify-html"),
            "build help must document --no-minify-html:\n{help}"
        );
    }

    #[test]
    fn build_strict_broken_links_absent_is_unspecified() {
        assert_eq!(
            build_strict_broken_links(&["zfb", "build"]),
            BuildStrictBrokenLinks::Unspecified
        );
    }

    #[test]
    fn build_strict_broken_links_flag_enables() {
        assert_eq!(
            build_strict_broken_links(&["zfb", "build", "--strict-broken"]),
            BuildStrictBrokenLinks::Enabled
        );
    }

    #[test]
    fn build_no_strict_broken_links_flag_disables() {
        assert_eq!(
            build_strict_broken_links(&["zfb", "build", "--no-strict-broken"]),
            BuildStrictBrokenLinks::Disabled
        );
    }

    #[test]
    fn build_strict_broken_links_flags_conflict() {
        let err = Cli::try_parse_from(["zfb", "build", "--strict-broken", "--no-strict-broken"])
            .expect_err("conflicting strict-broken flags must be rejected");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn build_help_documents_strict_broken_links_flags() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let build = cmd
            .find_subcommand_mut("build")
            .expect("build subcommand exists");
        let help = build.render_long_help().to_string();
        assert!(
            help.contains("--strict-broken"),
            "build help must document --strict-broken:\n{help}"
        );
        assert!(
            help.contains("--no-strict-broken"),
            "build help must document --no-strict-broken:\n{help}"
        );
    }

    #[test]
    fn build_strict_content_bridge_absent_is_unspecified() {
        assert_eq!(
            build_strict_content_bridge(&["zfb", "build"]),
            BuildStrictContentBridge::Unspecified
        );
    }

    #[test]
    fn build_strict_content_bridge_flag_enables() {
        assert_eq!(
            build_strict_content_bridge(&["zfb", "build", "--strict-content-bridge"]),
            BuildStrictContentBridge::Enabled
        );
    }

    #[test]
    fn build_no_strict_content_bridge_flag_disables() {
        assert_eq!(
            build_strict_content_bridge(&["zfb", "build", "--no-strict-content-bridge"]),
            BuildStrictContentBridge::Disabled
        );
    }

    #[test]
    fn build_strict_content_bridge_flags_conflict() {
        let err = Cli::try_parse_from([
            "zfb",
            "build",
            "--strict-content-bridge",
            "--no-strict-content-bridge",
        ])
        .expect_err("conflicting strict-content-bridge flags must be rejected");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn build_help_documents_strict_content_bridge_flags() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let build = cmd
            .find_subcommand_mut("build")
            .expect("build subcommand exists");
        let help = build.render_long_help().to_string();
        assert!(
            help.contains("--strict-content-bridge"),
            "build help must document --strict-content-bridge:\n{help}"
        );
        assert!(
            help.contains("--no-strict-content-bridge"),
            "build help must document --no-strict-content-bridge:\n{help}"
        );
    }

    #[test]
    fn build_strict_plain_css_imports_absent_is_unspecified() {
        assert_eq!(
            build_strict_plain_css_imports(&["zfb", "build"]),
            BuildStrictPlainCssImports::Unspecified
        );
    }

    #[test]
    fn build_strict_plain_css_imports_flag_enables() {
        assert_eq!(
            build_strict_plain_css_imports(&["zfb", "build", "--strict-plain-css-imports"]),
            BuildStrictPlainCssImports::Enabled
        );
    }

    #[test]
    fn build_no_strict_plain_css_imports_flag_disables() {
        assert_eq!(
            build_strict_plain_css_imports(&["zfb", "build", "--no-strict-plain-css-imports"]),
            BuildStrictPlainCssImports::Disabled
        );
    }

    #[test]
    fn build_strict_plain_css_imports_flags_conflict() {
        let err = Cli::try_parse_from([
            "zfb",
            "build",
            "--strict-plain-css-imports",
            "--no-strict-plain-css-imports",
        ])
        .expect_err("conflicting strict-plain-css-imports flags must be rejected");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn build_help_documents_strict_plain_css_imports_flags() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let build = cmd
            .find_subcommand_mut("build")
            .expect("build subcommand exists");
        let help = build.render_long_help().to_string();
        assert!(help.contains("--strict-plain-css-imports"), "{help}");
        assert!(help.contains("--no-strict-plain-css-imports"), "{help}");
    }

    #[test]
    fn build_emit_render_artifacts_absent_is_unspecified() {
        assert_eq!(
            build_emit_render_artifacts(&["zfb", "build"]),
            BuildEmitRenderArtifacts::Unspecified
        );
    }

    #[test]
    fn build_emit_render_artifacts_flag_enables() {
        assert_eq!(
            build_emit_render_artifacts(&["zfb", "build", "--emit-render-artifacts"]),
            BuildEmitRenderArtifacts::Enabled
        );
    }

    #[test]
    fn build_no_emit_render_artifacts_flag_disables() {
        assert_eq!(
            build_emit_render_artifacts(&["zfb", "build", "--no-emit-render-artifacts"]),
            BuildEmitRenderArtifacts::Disabled
        );
    }

    #[test]
    fn build_emit_render_artifacts_flags_conflict() {
        let err = Cli::try_parse_from([
            "zfb",
            "build",
            "--emit-render-artifacts",
            "--no-emit-render-artifacts",
        ])
        .expect_err("conflicting emit-render-artifacts flags must be rejected");
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn build_help_documents_emit_render_artifacts_flags() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let build = cmd
            .find_subcommand_mut("build")
            .expect("build subcommand exists");
        let help = build.render_long_help().to_string();
        assert!(
            help.contains("--emit-render-artifacts"),
            "build help must document --emit-render-artifacts:\n{help}"
        );
        assert!(
            help.contains("--no-emit-render-artifacts"),
            "build help must document --no-emit-render-artifacts:\n{help}"
        );
    }

    fn long_help(path: &[&str]) -> String {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let mut current = &mut cmd;
        for name in path {
            current = current
                .find_subcommand_mut(name)
                .unwrap_or_else(|| panic!("{name} subcommand exists"));
        }
        current.render_long_help().to_string()
    }

    fn help_entry<'a>(help: &'a str, label: &str) -> &'a str {
        let start = help
            .find(&format!("  {label} "))
            .unwrap_or_else(|| panic!("help documents {label}:\n{help}"));
        let rest = &help[start + 2..];
        let end = rest[1..].find("\n  ZFB_").map_or(rest.len(), |i| i + 1);
        &rest[..end]
    }

    #[test]
    fn dev_help_matches_boot_lazy_default() {
        use crate::commands::dev::{resolve_boot_lazy, BootLazyMode};
        let help = long_help(&["dev"]);
        let default_label = match resolve_boot_lazy(None) {
            BootLazyMode::Cold => "ZFB_DEV_BOOT_LAZY=cold",
            BootLazyMode::Auto => "ZFB_DEV_BOOT_LAZY=1",
            BootLazyMode::Off => "ZFB_DEV_BOOT_LAZY=0",
        };
        for label in [
            "ZFB_DEV_BOOT_LAZY=cold",
            "ZFB_DEV_BOOT_LAZY=1",
            "ZFB_DEV_BOOT_LAZY=0",
        ] {
            let entry = help_entry(&help, label);
            assert_eq!(
                entry.contains("Default."),
                label == default_label,
                "only {default_label} may be called the default:\n{entry}"
            );
        }
        assert_eq!(resolve_boot_lazy(Some("0")), BootLazyMode::Off);
        assert_eq!(resolve_boot_lazy(Some("1")), BootLazyMode::Auto);
        assert_eq!(resolve_boot_lazy(Some("cold")), BootLazyMode::Cold);
        assert!(!help.contains("Opt-in"), "{help}");
        assert!(!help.contains("Off by default"), "{help}");
        for label in [
            "ZFB_DEV_EAGER=1",
            "ZFB_LAZY_DEV_RENDER=0|1",
            "ZFB_DEV_DEFER_BUNDLE=0",
        ] {
            help_entry(&help, label);
        }
    }

    #[test]
    fn preview_help_matches_defaults_and_adapter_behavior() {
        use crate::commands::preview::{DEFAULT_PREVIEW_HOST, DEFAULT_PREVIEW_PORT};
        let help = long_help(&["preview"]);
        assert!(
            help.contains(&format!("then to `{DEFAULT_PREVIEW_PORT}`")),
            "{help}"
        );
        assert!(
            help.contains(&format!("then to `{DEFAULT_PREVIEW_HOST}`")),
            "{help}"
        );
        assert!(!help.contains("wrangler"), "{help}");
        assert!(
            help.contains("Ignored when an adapter is configured"),
            "{help}"
        );
    }

    #[test]
    fn build_help_describes_the_real_content_bridge_failure() {
        let help = long_help(&["build"]);
        assert!(!help.contains("data-zfb-content-fallback"), "{help}");
        assert!(help.contains("prepare-failed"), "{help}");
    }

    /// Help is for users: no tracker references or internal notes.
    #[test]
    fn no_help_text_mentions_issue_numbers_or_internals() {
        use clap::CommandFactory;
        fn walk(cmd: &mut clap::Command, path: String, out: &mut Vec<(String, String)>) {
            out.push((path.clone(), cmd.render_long_help().to_string()));
            let names: Vec<String> = cmd
                .get_subcommands()
                .map(|c| c.get_name().to_string())
                .collect();
            for name in names {
                let sub = cmd.find_subcommand_mut(&name).expect("listed subcommand");
                walk(sub, format!("{path} {name}"), out);
            }
        }
        let mut helps = Vec::new();
        walk(&mut Cli::command(), "zfb".to_string(), &mut helps);
        let issue_ref = |text: &str| {
            text.char_indices().any(|(i, c)| {
                c == '#'
                    && text[i + 1..]
                        .chars()
                        .take_while(char::is_ascii_digit)
                        .count()
                        >= 3
            })
        };
        for (path, help) in helps {
            assert!(!issue_ref(&help), "`{path} --help` names an issue:\n{help}");
            for word in ["issue", "epic", "None`", "Vite-style"] {
                assert!(
                    !help.to_lowercase().contains(&word.to_lowercase()),
                    "`{path} --help` contains {word:?}:\n{help}"
                );
            }
        }
    }

    fn css_args(argv: &[&str]) -> CssArgs {
        match Cli::try_parse_from(argv)
            .expect("parse css command")
            .command
        {
            Command::Css(args) => args,
            other => panic!("expected css subcommand, got {other:?}"),
        }
    }

    #[test]
    fn css_requires_input_and_output() {
        let error = Cli::try_parse_from(["zfb", "css"]).expect_err("css must require both paths");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn css_parses_all_paths_and_preserves_repeated_source_order() {
        let args = css_args(&[
            "zfb",
            "css",
            "--input",
            "entry.css",
            "--output",
            "dist/out.css",
            "--project-root",
            "project",
            "--source",
            "src/**/*.tsx",
            "--source",
            "../shared/**/*.mdx",
            "--source",
            "src/**/*.tsx",
        ]);
        assert_eq!(args.input, PathBuf::from("entry.css"));
        assert_eq!(args.output, PathBuf::from("dist/out.css"));
        assert_eq!(args.project_root, Some(PathBuf::from("project")));
        assert_eq!(
            args.source,
            ["src/**/*.tsx", "../shared/**/*.mdx", "src/**/*.tsx"]
        );
    }

    #[test]
    fn css_boolean_flags_default_off_and_parse_on() {
        let base = css_args(&["zfb", "css", "--input", "in.css", "--output", "out.css"]);
        assert!(!base.no_auto_source);
        assert!(!base.no_default_highlight_styles);
        assert_eq!(base.code_highlight_mode, None);

        let enabled = css_args(&[
            "zfb",
            "css",
            "--input",
            "in.css",
            "--output",
            "out.css",
            "--no-auto-source",
            "--no-default-highlight-styles",
            "--code-highlight-mode",
            "class",
        ]);
        assert!(enabled.no_auto_source);
        assert!(enabled.no_default_highlight_styles);
        assert_eq!(
            enabled.code_highlight_mode,
            Some(CssCodeHighlightMode::Class)
        );
    }

    #[test]
    fn css_accepts_both_highlight_modes_and_rejects_unknown_values() {
        assert_eq!(
            css_args(&[
                "zfb",
                "css",
                "--input",
                "in.css",
                "--output",
                "out.css",
                "--code-highlight-mode",
                "inline",
            ])
            .code_highlight_mode,
            Some(CssCodeHighlightMode::Inline)
        );
        let error = Cli::try_parse_from([
            "zfb",
            "css",
            "--input",
            "in.css",
            "--output",
            "out.css",
            "--code-highlight-mode",
            "invalid",
        ])
        .expect_err("unknown highlight mode must fail");
        assert_eq!(error.kind(), clap::error::ErrorKind::InvalidValue);
    }

    #[test]
    fn css_help_documents_wind_and_source_scope() {
        use clap::CommandFactory;
        let mut command = Cli::command();
        let css = command.find_subcommand_mut("css").expect("css exists");
        let help = css.render_long_help().to_string();
        for expected in [
            "--input",
            "--output",
            "--project-root",
            "--source",
            "--no-auto-source",
            "--code-highlight-mode",
            "--no-default-highlight-styles",
            "zudo-wind",
            "wind: false",
            "pages, components, layouts, content, and src",
        ] {
            assert!(
                help.contains(expected),
                "missing {expected:?} from:\n{help}"
            );
        }
    }

    #[test]
    fn wind_explain_and_audit_parse() {
        match Cli::try_parse_from([
            "zfb",
            "wind",
            "explain",
            "sm:hover:bg-panel",
            "--project-root",
            "project",
        ])
        .expect("wind explain parses")
        .command
        {
            Command::Wind(args) => match args.command {
                WindCommand::Explain(explain) => {
                    assert_eq!(explain.candidate.as_deref(), Some("sm:hover:bg-panel"));
                    assert_eq!(explain.project_root, Some(PathBuf::from("project")));
                }
                other => panic!("expected wind explain, got {other:?}"),
            },
            other => panic!("expected wind command, got {other:?}"),
        }

        match Cli::try_parse_from(["zfb", "wind", "audit", "--project-root", "project"])
            .expect("wind audit parses")
            .command
        {
            Command::Wind(args) => match args.command {
                WindCommand::Audit(audit) => {
                    assert_eq!(audit.project_root, Some(PathBuf::from("project")));
                    assert_eq!(audit.fail_on, None);
                    assert_eq!(audit.plan, WindAuditPlan::Standalone);
                    assert!(!audit.group);
                }
                other => panic!("expected wind audit, got {other:?}"),
            },
            other => panic!("expected wind command, got {other:?}"),
        }

        for (value, expected) in [
            ("error", WindAuditFailOn::Error),
            ("warning", WindAuditFailOn::Warning),
        ] {
            match Cli::try_parse_from(["zfb", "wind", "audit", "--fail-on", value])
                .expect("wind audit fail threshold parses")
                .command
            {
                Command::Wind(args) => match args.command {
                    WindCommand::Audit(audit) => assert_eq!(audit.fail_on, Some(expected)),
                    other => panic!("expected wind audit, got {other:?}"),
                },
                other => panic!("expected wind command, got {other:?}"),
            }
        }
    }

    #[test]
    fn wind_audit_plan_parses() {
        for (value, expected) in [
            ("standalone", WindAuditPlan::Standalone),
            ("build", WindAuditPlan::Build),
        ] {
            match Cli::try_parse_from(["zfb", "wind", "audit", "--plan", value])
                .expect("wind audit plan parses")
                .command
            {
                Command::Wind(args) => match args.command {
                    WindCommand::Audit(audit) => assert_eq!(audit.plan, expected),
                    other => panic!("expected wind audit, got {other:?}"),
                },
                other => panic!("expected wind command, got {other:?}"),
            }
        }
        assert!(Cli::try_parse_from(["zfb", "wind", "audit", "--plan", "dev"]).is_err());
    }

    #[test]
    fn wind_explain_stdin_json_and_leading_dash_candidates_parse() {
        let parse = |args: &[&str]| match Cli::try_parse_from(args)
            .expect("wind explain parses")
            .command
        {
            Command::Wind(args) => match args.command {
                WindCommand::Explain(explain) => explain,
                other => panic!("expected wind explain, got {other:?}"),
            },
            other => panic!("expected wind command, got {other:?}"),
        };
        let batch = parse(&["zfb", "wind", "explain", "--stdin", "--json"]);
        assert!(batch.stdin && batch.json && batch.candidate.is_none());
        let dashed = parse(&["zfb", "wind", "explain", "--", "-mt-hsp-md"]);
        assert_eq!(dashed.candidate.as_deref(), Some("-mt-hsp-md"));
        assert!(Cli::try_parse_from(["zfb", "wind", "explain", "p-4", "--stdin"]).is_err());
        assert!(Cli::try_parse_from(["zfb", "wind", "explain", "-mt-hsp-md"]).is_err());
    }

    #[test]
    fn wind_audit_json_and_severity_parse() {
        match Cli::try_parse_from([
            "zfb",
            "wind",
            "audit",
            "--json",
            "--group",
            "--severity",
            "auditInfo",
        ])
        .expect("wind audit parses")
        .command
        {
            Command::Wind(args) => match args.command {
                WindCommand::Audit(audit) => {
                    assert!(audit.json);
                    assert!(audit.group);
                    assert_eq!(audit.severity, Some(WindAuditSeverity::AuditInfo));
                }
                other => panic!("expected wind audit, got {other:?}"),
            },
            other => panic!("expected wind command, got {other:?}"),
        }
        assert!(Cli::try_parse_from(["zfb", "wind", "audit", "--severity", "info"]).is_err());
    }

    #[test]
    fn wind_manifest_parses_repeatable_sources_and_requires_producer_and_output() {
        match Cli::try_parse_from([
            "zfb",
            "wind",
            "manifest",
            "--producer",
            "ui",
            "--output",
            "dist/wind.json",
            "--source",
            "src/**/*.tsx",
            "--source",
            "lib",
            "--no-auto-source",
            "--config",
            "../site/zfb.config.ts",
            "--json",
        ])
        .expect("wind manifest parses")
        .command
        {
            Command::Wind(args) => match args.command {
                WindCommand::Manifest(manifest) => {
                    assert_eq!(manifest.producer, "ui");
                    assert_eq!(manifest.output, PathBuf::from("dist/wind.json"));
                    assert_eq!(manifest.source, ["src/**/*.tsx", "lib"]);
                    assert!(manifest.no_auto_source && manifest.json);
                    assert_eq!(
                        manifest.config,
                        Some(PathBuf::from("../site/zfb.config.ts"))
                    );
                }
                other => panic!("expected wind manifest, got {other:?}"),
            },
            other => panic!("expected wind command, got {other:?}"),
        }
        assert!(Cli::try_parse_from(["zfb", "wind", "manifest", "--output", "w.json"]).is_err());
        assert!(Cli::try_parse_from(["zfb", "wind", "manifest", "--producer", "ui"]).is_err());
    }

    #[test]
    fn wind_explain_requires_candidate() {
        let error = Cli::try_parse_from(["zfb", "wind", "explain"])
            .expect_err("wind explain requires a candidate");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn wind_help_lists_nested_commands() {
        use clap::CommandFactory;

        let mut command = Cli::command();
        let wind = command
            .find_subcommand_mut("wind")
            .expect("wind subcommand exists");
        let help = wind.render_long_help().to_string();
        assert!(help.contains("explain"), "wind help omits explain:\n{help}");
        assert!(help.contains("audit"), "wind help omits audit:\n{help}");
    }

    #[test]
    fn scratch_dir_flag_parses_on_dev_build_check_and_preview() {
        let path = Some(PathBuf::from("/tmp/s"));
        for sub in ["dev", "build", "check", "preview"] {
            let cli = Cli::try_parse_from(["zfb", sub, "--scratch-dir", "/tmp/s"]).expect("parse");
            let got = match cli.command {
                Command::Dev(a) => a.scratch.scratch_dir,
                Command::Build(a) => a.scratch.scratch_dir,
                Command::Check(a) => a.scratch.scratch_dir,
                Command::Preview(a) => a.scratch.scratch_dir,
                other => panic!("unexpected subcommand {other:?}"),
            };
            assert_eq!(got, path, "{sub}");
            let cli = Cli::try_parse_from(["zfb", sub]).expect("parse");
            let none = match cli.command {
                Command::Dev(a) => a.scratch.scratch_dir,
                Command::Build(a) => a.scratch.scratch_dir,
                Command::Check(a) => a.scratch.scratch_dir,
                Command::Preview(a) => a.scratch.scratch_dir,
                other => panic!("unexpected subcommand {other:?}"),
            };
            assert_eq!(none, None, "{sub}");
        }
    }
}
