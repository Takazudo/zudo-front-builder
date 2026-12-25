//! `zfb check` — typecheck + content schema validation.
//!
//! Astro ships `astro check`, which combines TypeScript strict-mode
//! typechecking with collection-schema validation. `zfb check` plays
//! the same role for zfb projects so `pnpm check` keeps working as the
//! Astro→zfb migration progresses (see super-epic
//! [zudolab/zudo-doc#473](https://github.com/zudolab/zudo-doc/issues/473)).
//!
//! ## What this command does
//!
//! 1. **Loads `zfb.config.json`** via [`crate::config::load_from_dir`].
//!    Reuses the same loader the build/dev commands use so we stay in
//!    sync with config-shape evolutions.
//! 2. **Walks every collection** declared in
//!    `config.collections[]`. For each entry it parses the frontmatter
//!    via [`zfb_content::frontmatter::extract`] and validates the
//!    resulting JSON value against the per-collection JSON Schema
//!    (`collections[].schema`) using [`zfb_content::schema::validate`].
//! 3. **Invokes `tsc --noEmit`** as a subprocess. Resolution order:
//!    `node_modules/.bin` first (native `.exe`/`.cmd`/`.bat` on Windows,
//!    extensionless `tsc` on Unix),
//!    falling back to a globally-installed `tsc` on `$PATH`. On Windows
//!    the PATH fallback returns the resolved shim path (e.g.
//!    `/usr/local/bin/tsc.cmd`) rather than a bare `"tsc"` name. The
//!    subprocess inherits stdio so the user sees tsc's normal report
//!    verbatim. Skip with `--skip-tsc`.
//!
//! Either failure mode produces a non-zero exit. The tally line at the
//! end (`✗ 1 schema violation, 2 type errors`) gives the user a single
//! place to look for the bottom line.
//!
//! ## Error rendering
//!
//! Schema violations are framed with a one-line per-issue summary. The
//! full file:line context for tsc errors is whatever tsc emits — we do
//! not wrap or filter it. (The error-ux topic running in parallel is
//! building a framed-error renderer; once it lands, the schema-issue
//! path here can adopt it. Until then, plain prose keeps the surface
//! minimal and predictable.)

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use anyhow::{anyhow, bail, Context, Result};

use zfb_content::frontmatter;
use zfb_content::schema as zfb_schema;
use zfb_content::RequestParamTier;
use zfb_router::Router;

use crate::cli::CheckArgs;
use crate::config::{self, CollectionDef};
use crate::output;
use crate::render_pipeline::{build_prerender_map, render_ssr_request_param_finding};

pub async fn run(args: &CheckArgs) -> Result<()> {
    let project_root =
        zfb_types::current_dir_long().context("failed to read current working directory")?;

    let mut cfg = config::load_from_dir(&project_root)
        .await
        .context("failed to load project configuration")?;
    // Validate-only: the define never reaches tsc or schema validation.
    config::apply_define_overrides(&mut cfg, &args.define.define);

    // Held until `run` returns. `check` writes nothing, so there is no
    // layout to thread.
    let scratch = crate::commands::scratch_dir::resolve_from_env(
        &project_root,
        &cfg,
        &cfg.out_dir,
        args.scratch.scratch_dir.as_deref(),
    )?;

    let mut schema_issues: Vec<String> = Vec::new();
    for collection in &cfg.collections {
        match validate_collection(&project_root, collection) {
            Ok(found) => schema_issues.extend(found),
            Err(e) => {
                // A walker error (bad YAML, missing dir we couldn't
                // read, etc.) counts as a check failure — fold it into
                // the same issue list so the final tally is honest.
                schema_issues.push(format!("{}: {}", collection.name, e));
            }
        }
    }

    for issue in &schema_issues {
        output::error(format!("schema: {issue}"));
    }

    // SSR route-contract guard (#2354): unlike `zfb dev` / `zfb build`
    // (warning only, exit code unchanged), `zfb check` is the explicit
    // lint surface — this is where the bug class gets caught before
    // deploy, so a finding here fails the check.
    //
    // Tier-gated since #2361. Only the STRONG tier fails:
    //   - Strong  = the parameter is annotated `Request` (not shadowed), or
    //               it is named `request`/`req` AND the body reads a
    //               `Request`-only member. Near-conclusive, so it is worth
    //               breaking a build over.
    //   - Heuristic = named `request`/`req` and nothing more. A props
    //               object can legitimately carry that name, and there is
    //               no suppression mechanism, so hard-failing here would
    //               trap a correct project with no way out. It warns.
    //
    // The behavioural-evidence half of Strong is what keeps this
    // enforceable for `.js` / `.jsx` routes, which cannot carry a TS
    // annotation at all — without it, Strong would be unreachable there
    // and the gate would be decorative for those pages.
    let all_ssr_findings = collect_ssr_request_param_findings(&project_root)?;
    let (ssr_findings, ssr_warnings): (Vec<_>, Vec<_>) = all_ssr_findings
        .into_iter()
        .partition(|f| f.tier == RequestParamTier::Strong);
    for finding in &ssr_findings {
        output::error(render_ssr_request_param_finding(finding));
    }
    for finding in &ssr_warnings {
        output::warn(render_ssr_request_param_finding(finding));
    }

    // A file can be reached through pages, a component import, or a
    // collection. Scan authored source once by its location, independently
    // of tsc (including --skip-tsc).
    for diagnostic in
        collect_authored_pragma_warnings(&project_root, &cfg.out_dir, scratch.layout().root())
    {
        output::build_diagnostic(&diagnostic);
    }

    // tsc without a tsconfig.json prints its help and exits 1, which is not
    // a type error (R21).
    let tsc_ran = !args.skip_tsc && project_root.join("tsconfig.json").is_file();
    let tsc_failed = if args.skip_tsc {
        output::info("skipping tsc (--skip-tsc)");
        false
    } else if !tsc_ran {
        output::info("skipping tsc: no tsconfig.json in the project root");
        false
    } else {
        run_tsc(&project_root)?
    };

    if !schema_issues.is_empty() || !ssr_findings.is_empty() || tsc_failed {
        let parts = render_summary(schema_issues.len(), ssr_findings.len(), tsc_failed);
        bail!("{}", parts);
    }

    output::success(render_success(cfg.collections.len(), !tsc_ran));
    Ok(())
}

fn render_success(collections: usize, tsc_skipped: bool) -> String {
    let plural = if collections == 1 { "" } else { "s" };
    if tsc_skipped {
        format!("checked {collections} collection{plural} — no errors (tsc skipped)")
    } else {
        format!("checked {collections} collection{plural} and tsc — no errors")
    }
}

/// Walk one collection and validate every entry's frontmatter against
/// the declared schema. Returns a flat list of human-readable issues.
/// Collections without a `schema` field are walked anyway (so syntax
/// errors in frontmatter still surface), they just don't get
/// schema-shape checks.
fn validate_collection(project_root: &Path, collection: &CollectionDef) -> Result<Vec<String>> {
    let dir = project_root.join(&collection.path);
    if !dir.exists() {
        // Loading the config already warned (ZB036); nothing to validate.
        return Ok(Vec::new());
    }

    // Same membership rules as the build's collection walker: dotfiles and
    // dot-directories are skipped, links follow R11, and the include / exclude
    // globs apply (#5128). Without the shared list, check validated (and
    // failed on) `.trash/old.md` or `.wip.md` that the build never sees.
    let filter = zfb_content::collection::CollectionFilter::new(
        collection.include.as_deref(),
        collection.exclude.as_deref(),
        collection.id_strip_suffix.as_deref(),
    )
    .with_context(|| format!("collection {:?}: invalid filter glob", collection.name))?;
    let files = zfb_content::collection::collection_entry_files(&dir, &filter).map_err(|e| {
        anyhow!(
            "reading collection {:?} at {}: {}",
            collection.name,
            dir.display(),
            e
        )
    })?;

    let mut issues = Vec::new();
    for path in &files {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                issues.push(format!("{}: io error reading file: {}", path.display(), e));
                continue;
            }
        };
        let uf = match frontmatter::extract(path, &raw) {
            Ok(uf) => uf,
            Err(e) => {
                issues.push(format!(
                    "{}: frontmatter parse error: {}",
                    path.display(),
                    e
                ));
                continue;
            }
        };

        if let Some(schema) = &collection.schema {
            // No or empty frontmatter parses to null, but the content index
            // hands pages `{}` for it (`content_index::build_content_index`), so validate
            // what pages actually receive (#5129).
            let data = if uf.value.is_null() {
                serde_json::Value::Object(serde_json::Map::new())
            } else {
                uf.value
            };
            for issue in zfb_schema::validate(&data, schema) {
                issues.push(format!(
                    "{}: collection {:?}: {}",
                    path.display(),
                    collection.name,
                    issue
                ));
            }
        }
    }
    Ok(issues)
}

/// Scan `project_root/pages` (when present) and return every SSR
/// route-contract finding the detector's gate raises (#2352's
/// `ssr_request_param_tier`, wired via `render_pipeline::build_prerender_map`
/// — #2354). `zfb check` is the one consumer of the three with no route
/// list today: it loads `zfb.config.json`, walks `config.collections[]`,
/// and shells out to `tsc`, but never scans `pages/` on its own.
///
/// Deliberately scans `project_root/pages` ONLY. It does not reproduce
/// `build.rs`'s package-route overlay
/// (`crate::commands::package_routes::resolve_build_pages_root`), which
/// requires booting the plugin host — a lint command staying a lint
/// command (no bundler, no V8, no plugin host) is worth the declared
/// blind spot this leaves: a package-*injected* `prerender = false`
/// route goes unlinted here, though `zfb dev` and `zfb build` still
/// cover it.
///
/// A project with **no** `pages/` directory leaves `zfb check` behaving
/// exactly as it does today — no error, no new output. Collection-only
/// and library projects run `zfb check` too, and `build.rs`'s hard "no
/// `pages/` directory found" error is a *build* behaviour that must not
/// leak into this lint command.
fn collect_ssr_request_param_findings(
    project_root: &Path,
) -> Result<Vec<crate::render_pipeline::SsrRequestParamFinding>> {
    let pages_dir = project_root.join("pages");
    if !pages_dir.is_dir() {
        return Ok(Vec::new());
    }
    let router = Router::scan(&pages_dir)
        .map_err(anyhow::Error::from)
        .with_context(|| format!("scanning routes under {}", pages_dir.display()))?;
    let (_prerender_map, findings) =
        build_prerender_map(router.routes(), project_root, |msg| output::warn(msg));
    Ok(findings)
}

fn collect_authored_pragma_warnings(
    project_root: &Path,
    out_dir: &Path,
    scratch_root: &Path,
) -> Vec<zfb_types::build_diagnostics::BuildDiagnostic> {
    let output = if out_dir.is_absolute() {
        out_dir.to_path_buf()
    } else {
        project_root.join(out_dir)
    };
    let files = authored_pragma_candidates(project_root, &output, scratch_root);
    files
        .into_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(project_root.join(&file)).ok()?;
            let pragma = zfb_build::jsx_pragma::find_jsx_import_source(
                &source,
                file.extension().is_some_and(|ext| ext == "tsx"),
            )?;
            let message = zfb_build::jsx_pragma::foreign_pragma_message(&pragma)?;
            let mut diagnostic = zfb_types::build_diagnostics::BuildDiagnostic::new(
                zfb_types::build_diagnostics::codes::FOREIGN_JSX_PRAGMA,
                zfb_types::build_diagnostics::DiagnosticSeverity::Warning,
                message,
            );
            diagnostic.file = Some(zfb_types::path_to_posix_string(&file));
            diagnostic.line = u32::try_from(pragma.line).ok();
            diagnostic.byte_column = u32::try_from(pragma.byte_column).ok();
            Some(diagnostic)
        })
        .collect()
}

/// Folder names the authored-pragma walk never enters.
const PRAGMA_SKIPPED_DIRS: &[&str] = &["node_modules", "target", "worktrees", "dist", "coverage"];

fn pragma_skipped_name(name: &str) -> bool {
    name.starts_with('.') || PRAGMA_SKIPPED_DIRS.contains(&name)
}

/// Every authored `.tsx` / `.jsx` file below `project_root`, relative to
/// it and sorted, outside the output and scratch folders and the skipped
/// folder names.
///
/// #5319: links whose target stays inside the project are followed like
/// the page and content walks do (R11); a link that leaves the project,
/// points nowhere, loops, or lands in the output, scratch or a skipped
/// folder is not. A file reached both directly and through a link is
/// listed once, under its direct path. zfb 10.1.0 skipped every link.
fn authored_pragma_candidates(project_root: &Path, output: &Path, scratch: &Path) -> Vec<PathBuf> {
    let real = |path: &Path| {
        zfb_types::helpers::canonicalize_existing_prefix(path).unwrap_or_else(|| path.to_path_buf())
    };
    let real_root = real(project_root);
    let generated = [real(output), real(scratch)];
    let link_allowed = |link: &Path| {
        let verdict = zfb_types::links::link_verdict(link, &[project_root]);
        zfb_types::links::warn_skipped_link(link, &verdict);
        if verdict != zfb_types::links::LinkVerdict::Follow {
            return false;
        }
        let Ok(target) = std::fs::canonicalize(link) else {
            return false;
        };
        if generated
            .iter()
            .any(|dir| target.starts_with(dir) || dir.starts_with(&target))
        {
            return false;
        }
        // A link gives a dot-folder a visible name, so only the tool and
        // output folder names are refused at the target.
        let inside = target.strip_prefix(&real_root).unwrap_or(&target);
        !inside.components().any(|part| {
            part.as_os_str()
                .to_str()
                .is_some_and(|name| PRAGMA_SKIPPED_DIRS.contains(&name))
        })
    };
    let mut direct = Vec::new();
    let mut linked = Vec::new();
    // The advisory must not make an otherwise successful check fail
    // because an unrelated directory cannot be read: walk errors are skipped.
    for entry in walkdir::WalkDir::new(project_root)
        .follow_links(true)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let path = entry.path();
            if path.starts_with(output) || path.starts_with(scratch) {
                return false;
            }
            if entry.file_type().is_dir()
                && entry.file_name().to_str().is_some_and(pragma_skipped_name)
            {
                return false;
            }
            !entry.path_is_symlink() || link_allowed(path)
        })
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if !entry.file_type().is_file()
            || !matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("tsx" | "jsx")
            )
        {
            continue;
        }
        let Ok(rel) = path.strip_prefix(project_root) else {
            continue;
        };
        let Ok(target) = std::fs::canonicalize(path) else {
            continue;
        };
        if real_root.join(rel) == target {
            direct.push((rel.to_path_buf(), target));
        } else {
            linked.push((rel.to_path_buf(), target));
        }
    }
    let mut seen: std::collections::HashSet<PathBuf> =
        direct.iter().map(|(_, target)| target.clone()).collect();
    let mut files: Vec<PathBuf> = direct.into_iter().map(|(rel, _)| rel).collect();
    for (rel, target) in linked {
        if seen.insert(target) {
            files.push(rel);
        }
    }
    files.sort();
    files
}

/// Run `tsc --noEmit` as a subprocess. Returns `true` if tsc reported
/// any errors (non-zero exit), `false` if clean.
///
/// Resolution order: prefer `<project>/node_modules/.bin/tsc` (so the
/// version pinned in the project's lockfile wins), fall back to `tsc`
/// on `$PATH`, fall back to "tsc not found" with an actionable hint.
///
/// No manual cmd.exe /c wrapping is needed: Rust std ≥ 1.77.2 routes
/// explicit `.cmd`/`.bat` paths through cmd.exe automatically (BatBadBut
/// fix). If a future MSRV constraint drops below 1.77.2, revisit this.
fn run_tsc(project_root: &Path) -> Result<bool> {
    let tsc_bin = locate_tsc(project_root)?;
    output::info(format!("running {} --noEmit", tsc_bin.display()));

    let status = StdCommand::new(&tsc_bin)
        .arg("--noEmit")
        .current_dir(project_root)
        .status()
        .with_context(|| format!("failed to spawn {}", tsc_bin.display()))?;

    Ok(!status.success())
}

fn locate_tsc(project_root: &Path) -> Result<PathBuf> {
    let bin_dir = project_root.join("node_modules").join(".bin");
    // Preserve the existing Unix local-package fallback separately from PATH.
    let local_extensions = if cfg!(windows) {
        executable_extensions(true)
    } else {
        &["", ".cmd"]
    };
    if let Some(resolved) = find_executable_in_dir(&bin_dir, "tsc", local_extensions) {
        return Ok(resolved);
    }
    // Fall back to PATH lookup. Return the resolved path so that spawning
    // the explicit path (e.g. tsc.cmd on Windows) works correctly.
    if let Some(resolved) = which_in_path("tsc") {
        return Ok(resolved);
    }
    bail!(
        "could not find `tsc`. Install TypeScript (e.g. `pnpm add -D typescript`) or run with `--skip-tsc`.",
    )
}

/// Windows package managers also install an extensionless POSIX peer, which
/// CreateProcess cannot execute. Keep it out of the Windows search entirely.
/// Unix retains its extensionless-first lookup, including the prior .exe fallback.
fn executable_extensions(windows: bool) -> &'static [&'static str] {
    if windows {
        &[".exe", ".cmd", ".bat"]
    } else {
        &["", ".exe"]
    }
}

/// Search one directory using an ordered suffix list; an empty suffix permits
/// an extensionless launcher. A directory with a matching name is not a tool.
fn find_executable_in_dir(dir: &Path, name: &str, extensions: &[&str]) -> Option<PathBuf> {
    extensions
        .iter()
        .map(|ext| dir.join(format!("{name}{ext}")))
        .find(|candidate| candidate.is_file())
}

/// Preserve PATH directory precedence, applying the platform's suffix order
/// within each directory. Return the explicit path for native batch spawning.
fn which_in_path_with_exts(name: &str, extensions: &[&str]) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path).find_map(|dir| find_executable_in_dir(&dir, name, extensions))
}

fn which_in_path(name: &str) -> Option<PathBuf> {
    which_in_path_with_exts(name, executable_extensions(cfg!(windows)))
}

fn render_summary(schema_count: usize, ssr_count: usize, tsc_failed: bool) -> String {
    let mut parts = Vec::new();
    if schema_count > 0 {
        parts.push(format!(
            "{schema_count} schema violation{}",
            if schema_count == 1 { "" } else { "s" },
        ));
    }
    // Own labeled count (#2354) — folding this into `schema_count` would
    // make the tally ambiguous about which kind of issue was found.
    if ssr_count > 0 {
        parts.push(format!(
            "{ssr_count} SSR route contract violation{}",
            if ssr_count == 1 { "" } else { "s" },
        ));
    }
    if tsc_failed {
        parts.push("type errors".to_string());
    }
    if parts.is_empty() {
        // Defensive — render_summary shouldn't be called when all three
        // are absent. Keep the message non-empty so downstream `bail!`
        // has a signal.
        return "check failed".to_string();
    }
    format!("check failed: {}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::JsonSchema;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Self-cleaning temp dir; mirrors the helper in zfb-content's
    /// collection.rs tests so we don't depend on the `tempfile` crate
    /// for fixture work.
    struct TmpDir {
        path: PathBuf,
    }
    impl TmpDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "zfb-check-{label}-{nanos}-{n}-{pid}",
                pid = std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create tmp dir");
            Self { path: dir }
        }
    }
    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn write(root: &Path, rel: &str, contents: &str) {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, contents).unwrap();
    }

    #[test]
    fn pragma_advisories_include_components_and_exclude_generated_trees() {
        let tmp = TmpDir::new("pragma-walk");
        let root = &tmp.path;
        let foreign = "/** @jsxImportSource preact */\nexport const A = () => <p />;\n";
        write(root, "components/legacy.tsx", foreign);
        write(root, "components/nested/widget.jsx", foreign);
        write(
            root,
            "components/owned.tsx",
            "/** @jsxImportSource @takazudo/zfb/zudo-react */\nexport {};\n",
        );
        write(
            root,
            "components/string.tsx",
            "export const x = '/** @jsxImportSource preact */';\n",
        );
        for path in [
            "node_modules/x/a.tsx",
            "dist/a.tsx",
            ".zfb-build/a.tsx",
            "target/a.tsx",
        ] {
            write(root, path, foreign);
        }
        let warnings =
            collect_authored_pragma_warnings(root, Path::new("dist"), &root.join(".zfb-build"));
        assert_eq!(warnings.len(), 2);
        assert_eq!(warnings[0].file.as_deref(), Some("components/legacy.tsx"));
        assert_eq!(
            warnings[1].file.as_deref(),
            Some("components/nested/widget.jsx")
        );
        assert!(warnings
            .iter()
            .all(|d| d.code == "ZB005" && d.line == Some(1) && d.byte_column == Some(5)));
    }

    /// #5319: the pragma walk skipped every symbolic link, so a component
    /// reached only through `components/linked -> ../shared` was never
    /// checked. Links follow the page walk's rule: inside the project, not
    /// into the output, scratch or skipped folders, no loops, one report
    /// per file.
    #[cfg(unix)]
    #[test]
    fn pragma_advisories_follow_links_inside_the_project() {
        use std::os::unix::fs::symlink;
        let tmp = TmpDir::new("pragma-links");
        let base = tmp.path.canonicalize().unwrap();
        let root = base.join("proj");
        let foreign = "/** @jsxImportSource preact */\nexport const A = () => <p />;\n";
        write(&root, "shared/linked.tsx", foreign);
        write(&root, "dist/built.tsx", foreign);
        write(&root, ".zfb-build/work.tsx", foreign);
        write(&root, "node_modules/pkg/a.tsx", foreign);
        write(&base, "outside/far.tsx", foreign);
        std::fs::create_dir_all(root.join("components")).unwrap();
        symlink(root.join("shared"), root.join("components/linked")).unwrap();
        symlink(root.join("dist"), root.join("components/to-dist")).unwrap();
        symlink(root.join(".zfb-build"), root.join("components/to-scratch")).unwrap();
        symlink(
            root.join("node_modules/pkg"),
            root.join("components/to-pkg"),
        )
        .unwrap();
        symlink(base.join("outside"), root.join("components/to-outside")).unwrap();
        symlink(root.join("components"), root.join("components/loop")).unwrap();

        let warnings =
            collect_authored_pragma_warnings(&root, Path::new("dist"), &root.join(".zfb-build"));
        let files: Vec<_> = warnings.iter().filter_map(|d| d.file.as_deref()).collect();
        // Reached directly and through the link: reported once, directly.
        assert_eq!(files, ["shared/linked.tsx"]);

        std::fs::rename(root.join("shared"), root.join(".shared")).unwrap();
        std::fs::remove_file(root.join("components/linked")).unwrap();
        symlink(root.join(".shared"), root.join("components/linked")).unwrap();
        let warnings =
            collect_authored_pragma_warnings(&root, Path::new("dist"), &root.join(".zfb-build"));
        let files: Vec<_> = warnings.iter().filter_map(|d| d.file.as_deref()).collect();
        assert_eq!(files, ["components/linked/linked.tsx"]);
    }

    #[test]
    fn validate_collection_returns_empty_for_valid_entries() {
        let tmp = TmpDir::new("valid");
        write(
            &tmp.path,
            "content/blog/a.md",
            "---\ntitle: A\ndate: 2026-01-01\n---\nbody\n",
        );
        write(
            &tmp.path,
            "content/blog/b.md",
            "---\ntitle: B\ndate: 2026-02-02\n---\nbody\n",
        );

        let collection = CollectionDef {
            name: "blog".into(),
            path: PathBuf::from("content/blog"),
            schema: Some(
                JsonSchema::try_from_value(serde_json::json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "date": { "type": "string" }
                    },
                    "required": ["title", "date"]
                }))
                .unwrap(),
            ),
            include: None,
            exclude: None,
            id_strip_suffix: None,
            allow_outside_root: false,
            lifetime: Default::default(),
        };

        let issues = validate_collection(&tmp.path, &collection).unwrap();
        assert!(issues.is_empty(), "expected no issues, got: {issues:?}");
    }

    #[test]
    fn validate_collection_flags_type_mismatch_with_path() {
        let tmp = TmpDir::new("type-mismatch");
        write(
            &tmp.path,
            "content/docs/intro.md",
            "---\ntitle: Intro\nsidebar_position: \"1\"\n---\nbody\n",
        );

        let collection = CollectionDef {
            name: "docs".into(),
            path: PathBuf::from("content/docs"),
            schema: Some(
                JsonSchema::try_from_value(serde_json::json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "sidebar_position": { "type": "number" }
                    },
                    "required": ["title"]
                }))
                .unwrap(),
            ),
            include: None,
            exclude: None,
            id_strip_suffix: None,
            allow_outside_root: false,
            lifetime: Default::default(),
        };

        let issues = validate_collection(&tmp.path, &collection).unwrap();
        assert_eq!(issues.len(), 1, "issues: {issues:?}");
        let msg = &issues[0];
        assert!(msg.contains("intro.md"), "should name the file: {msg}");
        assert!(msg.contains("sidebar_position"), "{msg}");
        assert!(msg.contains("expected number"), "{msg}");
    }

    #[test]
    fn validate_collection_flags_missing_required_field() {
        let tmp = TmpDir::new("missing-required");
        write(
            &tmp.path,
            "content/blog/post.md",
            "---\ndate: 2026-04-28\n---\nbody\n",
        );

        let collection = CollectionDef {
            name: "blog".into(),
            path: PathBuf::from("content/blog"),
            schema: Some(
                JsonSchema::try_from_value(serde_json::json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "date": { "type": "string" }
                    },
                    "required": ["title", "date"]
                }))
                .unwrap(),
            ),
            include: None,
            exclude: None,
            id_strip_suffix: None,
            allow_outside_root: false,
            lifetime: Default::default(),
        };

        let issues = validate_collection(&tmp.path, &collection).unwrap();
        assert_eq!(issues.len(), 1, "issues: {issues:?}");
        assert!(issues[0].contains("title"), "{}", issues[0]);
        assert!(issues[0].contains("missing"), "{}", issues[0]);
    }

    #[test]
    fn validate_collection_with_no_schema_skips_shape_check() {
        // Without a schema, an entry whose frontmatter parses cleanly
        // produces zero issues regardless of shape.
        let tmp = TmpDir::new("no-schema");
        write(
            &tmp.path,
            "content/blog/a.md",
            "---\nwhatever: 7\n---\nbody\n",
        );

        let collection = CollectionDef {
            name: "blog".into(),
            path: PathBuf::from("content/blog"),
            schema: None,
            include: None,
            exclude: None,
            id_strip_suffix: None,
            allow_outside_root: false,
            lifetime: Default::default(),
        };

        let issues = validate_collection(&tmp.path, &collection).unwrap();
        assert!(
            issues.is_empty(),
            "schema-less collection produced issues: {issues:?}"
        );
    }

    #[test]
    fn validate_collection_flags_malformed_frontmatter() {
        let tmp = TmpDir::new("bad-yaml");
        write(
            &tmp.path,
            "content/blog/bad.md",
            "---\ntitle: [unterminated\n---\nbody\n",
        );

        let collection = CollectionDef {
            name: "blog".into(),
            path: PathBuf::from("content/blog"),
            schema: None,
            include: None,
            exclude: None,
            id_strip_suffix: None,
            allow_outside_root: false,
            lifetime: Default::default(),
        };

        let issues = validate_collection(&tmp.path, &collection).unwrap();
        assert_eq!(issues.len(), 1);
        assert!(
            issues[0].contains("frontmatter parse error"),
            "{}",
            issues[0]
        );
    }

    fn blog_collection(schema: serde_json::Value) -> CollectionDef {
        CollectionDef {
            name: "blog".into(),
            path: PathBuf::from("content/blog"),
            schema: Some(JsonSchema::try_from_value(schema).unwrap()),
            include: None,
            exclude: None,
            id_strip_suffix: None,
            allow_outside_root: false,
            lifetime: Default::default(),
        }
    }

    /// #5128: the build's collection walker skips dotfiles and never
    /// descends into dot-directories, so `zfb check` must not validate
    /// (and fail on) entries the build never sees.
    #[test]
    fn validate_collection_skips_dot_files_and_dot_directories_like_the_build() {
        let tmp = TmpDir::new("dot-entries");
        write(&tmp.path, "content/blog/a.md", "---\ntitle: A\n---\nbody\n");
        write(
            &tmp.path,
            "content/blog/.wip.md",
            "---\ntitle: 7\n---\nbody\n",
        );
        write(
            &tmp.path,
            "content/blog/.trash/old.md",
            "---\ndate: x\n---\nbody\n",
        );
        write(
            &tmp.path,
            "content/blog/sub/.hidden/deep.mdx",
            "---\n---\nbody\n",
        );

        let collection = blog_collection(serde_json::json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"]
        }));

        let issues = validate_collection(&tmp.path, &collection).unwrap();
        assert!(issues.is_empty(), "dot entries were validated: {issues:?}");
    }

    /// #5129: an entry without frontmatter reaches pages as `{}` (the
    /// content index normalises null), so check validates it as `{}`.
    #[test]
    fn validate_collection_treats_missing_or_empty_frontmatter_as_empty_object() {
        let tmp = TmpDir::new("empty-frontmatter");
        write(&tmp.path, "content/blog/none.md", "just a body\n");
        write(&tmp.path, "content/blog/empty.md", "---\n---\nbody\n");

        let optional = blog_collection(serde_json::json!({
            "type": "object",
            "properties": { "title": { "type": "string" } }
        }));
        let issues = validate_collection(&tmp.path, &optional).unwrap();
        assert!(issues.is_empty(), "empty frontmatter rejected: {issues:?}");

        let required = blog_collection(serde_json::json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"]
        }));
        let issues = validate_collection(&tmp.path, &required).unwrap();
        assert_eq!(issues.len(), 2, "issues: {issues:?}");
        for msg in &issues {
            assert!(msg.contains("title") && msg.contains("missing"), "{msg}");
            assert!(!msg.contains("got null"), "{msg}");
        }
    }

    // ----- SSR request-param route discovery (#2354) -----

    /// A project with no `pages/` directory at all must leave `zfb check`
    /// behaving exactly as it does today — no error, no finding.
    /// Collection-only and library projects run `zfb check` too.
    #[test]
    fn collect_ssr_request_param_findings_is_empty_without_pages_dir() {
        let tmp = TmpDir::new("no-pages-dir");
        let findings = collect_ssr_request_param_findings(&tmp.path).unwrap();
        assert!(findings.is_empty(), "findings: {findings:?}");
    }

    /// A clean project (a correctly-shaped SSR handler) reports zero
    /// findings.
    #[test]
    fn collect_ssr_request_param_findings_is_empty_for_clean_project() {
        let tmp = TmpDir::new("clean-project");
        write(
            &tmp.path,
            "pages/api/ping.tsx",
            "export const frontmatter = { title: \"Ping\" };\n\
             export const prerender = false;\n\
             export default function Handler() {\n  return new Response('ok');\n}\n",
        );

        let findings = collect_ssr_request_param_findings(&tmp.path).unwrap();
        assert!(findings.is_empty(), "findings: {findings:?}");
    }

    /// The broken `(request: Request)` shape on a `prerender = false`
    /// route under `project_root/pages` yields exactly one finding —
    /// this is what drives `zfb check`'s non-zero exit and its own
    /// labeled tally count.
    #[test]
    fn collect_ssr_request_param_findings_finds_broken_handler_under_pages() {
        let tmp = TmpDir::new("broken-handler");
        write(
            &tmp.path,
            "pages/api/submit.tsx",
            "export const frontmatter = { title: \"Submit\" };\n\
             export const prerender = false;\n\
             export default async function Handler(request: Request) {\n\
             \x20\x20return new Response('ok');\n\
             }\n",
        );

        let findings = collect_ssr_request_param_findings(&tmp.path).unwrap();
        assert_eq!(findings.len(), 1, "findings: {findings:?}");
        assert_eq!(findings[0].route, "/api/submit");
    }

    /// #2361: the tier→severity mapping this command now applies.
    /// `collect_…` returns BOTH tiers (dev/build warn on both); it is
    /// `run`'s partition that decides which ones fail the check. These
    /// pin the tiers the partition will see, so a detector change that
    /// silently reclassified a shape would fail here.
    #[test]
    fn collect_ssr_request_param_findings_reports_tier_per_shape() {
        use zfb_content::RequestParamTier;

        // Annotated `Request`, nothing shadowing it → Strong → fails check.
        let strong = TmpDir::new("tier-strong");
        write(
            &strong.path,
            "pages/api/a.tsx",
            "export const prerender = false;\n\
             export default async function H(request: Request) { return new Response('ok'); }\n",
        );
        let f = collect_ssr_request_param_findings(&strong.path).unwrap();
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].tier, RequestParamTier::Strong);

        // A plain-JS route: no annotation possible, but the body reads
        // `.method`. Behavioural evidence must reach Strong, or the gate
        // would be decorative for every `.js` / `.jsx` API route.
        let js = TmpDir::new("tier-strong-js");
        write(
            &js.path,
            "pages/api/b.js",
            "export const prerender = false;\n\
             export default async function H(request) {\n\
             \x20\x20if (request.method !== 'POST') return new Response('no', { status: 405 });\n\
             \x20\x20return new Response('ok');\n\
             }\n",
        );
        let f = collect_ssr_request_param_findings(&js.path).unwrap();
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(
            f[0].tier,
            RequestParamTier::Strong,
            "an unannotated JS handler reading `.method` must still be Strong"
        );

        // Named `request` but never touches a `Request`-only member →
        // Heuristic → warns, does NOT fail the check. This is the escape
        // hatch for a legitimately-named props parameter.
        let heuristic = TmpDir::new("tier-heuristic");
        write(
            &heuristic.path,
            "pages/api/c.tsx",
            "export const prerender = false;\n\
             export default function H(request) { return new Response(String(request.title)); }\n",
        );
        let f = collect_ssr_request_param_findings(&heuristic.path).unwrap();
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].tier, RequestParamTier::Heuristic);

        // A shadowed `Request` annotation must not be Strong.
        let shadowed = TmpDir::new("tier-shadowed");
        write(
            &shadowed.path,
            "pages/api/d.tsx",
            "import type { Request } from \"../../types\";\n\
             export const prerender = false;\n\
             export default function H(request: Request) { return new Response('ok'); }\n",
        );
        let f = collect_ssr_request_param_findings(&shadowed.path).unwrap();
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(
            f[0].tier,
            RequestParamTier::Heuristic,
            "a locally-shadowed `Request` must not hard-fail the check"
        );
    }

    #[test]
    fn render_summary_shapes() {
        assert_eq!(
            render_summary(1, 0, false),
            "check failed: 1 schema violation"
        );
        assert_eq!(
            render_summary(3, 0, false),
            "check failed: 3 schema violations"
        );
        assert_eq!(render_summary(0, 0, true), "check failed: type errors");
        assert_eq!(
            render_summary(2, 0, true),
            "check failed: 2 schema violations, type errors"
        );
    }

    /// #2354: the SSR route-contract count gets its own label, distinct
    /// from the schema-violation count — folding the two together would
    /// make the tally ambiguous about which kind of issue was found.
    #[test]
    fn render_summary_labels_ssr_findings_separately() {
        assert_eq!(
            render_summary(0, 1, false),
            "check failed: 1 SSR route contract violation"
        );
        assert_eq!(
            render_summary(0, 2, false),
            "check failed: 2 SSR route contract violations"
        );
        assert_eq!(
            render_summary(1, 1, true),
            "check failed: 1 schema violation, 1 SSR route contract violation, type errors"
        );
    }

    // Serialize PATH-mutating tests to avoid races between test threads.
    static PATH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Save the current PATH, set it to `new_path`, run `f`, then restore.
    fn with_path<F: FnOnce()>(new_path: &std::ffi::OsStr, f: F) {
        let _guard = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = env::var_os("PATH");
        env::set_var("PATH", new_path);
        f();
        match saved {
            Some(v) => env::set_var("PATH", v),
            None => env::remove_var("PATH"),
        }
    }

    #[test]
    fn which_in_path_with_exts_finds_bare_name() {
        let tmp = TmpDir::new("bare-name");
        // Write a file with bare name (no extension).
        std::fs::write(tmp.path.join("tsc"), "").unwrap();

        with_path(tmp.path.as_os_str(), || {
            let result = which_in_path_with_exts("tsc", &[""]);
            assert!(result.is_some(), "expected Some, got None");
            let p = result.unwrap();
            assert!(p.is_absolute(), "path should be absolute: {}", p.display());
            assert_eq!(p.file_name().unwrap().to_str().unwrap(), "tsc");
        });
    }

    #[test]
    fn which_in_path_with_exts_finds_cmd_extension_on_any_os() {
        let tmp = TmpDir::new("cmd-ext");
        // Write tsc.cmd — this tests extension probing on Linux CI too.
        std::fs::write(tmp.path.join("tsc.cmd"), "").unwrap();

        with_path(tmp.path.as_os_str(), || {
            let result = which_in_path_with_exts("tsc", &[".cmd"]);
            assert!(result.is_some(), "expected Some, got None");
            let p = result.unwrap();
            let name = p.file_name().unwrap().to_str().unwrap();
            assert_eq!(
                name,
                "tsc.cmd",
                "path should end in tsc.cmd, got: {}",
                p.display()
            );
        });
    }

    #[test]
    fn which_in_path_with_exts_returns_none_when_absent() {
        let tmp = TmpDir::new("absent");
        // No tsc* files in the tmp dir.

        with_path(tmp.path.as_os_str(), || {
            let result = which_in_path_with_exts("tsc", &[".cmd", ".bat"]);
            assert!(result.is_none(), "expected None, got {:?}", result);
        });
    }

    #[test]
    fn locate_tsc_returns_resolved_path_not_bare_name() {
        // Use the project-local candidate path (node_modules/.bin/tsc) so
        // no PATH mutation is needed — the local check runs first in locate_tsc.
        let tmp = TmpDir::new("locate-tsc");
        let bin_dir = tmp.path.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(
            bin_dir.join(if cfg!(windows) { "tsc.cmd" } else { "tsc" }),
            "",
        )
        .unwrap();

        let result = locate_tsc(&tmp.path).expect("locate_tsc should succeed");
        assert!(
            result.is_absolute(),
            "resolved path should be absolute, got: {}",
            result.display()
        );
        assert_ne!(
            result,
            PathBuf::from("tsc"),
            "locate_tsc must not return bare 'tsc'"
        );
    }

    #[test]
    fn windows_lookup_ignores_posix_peer_and_prefers_native_files() {
        let tmp = TmpDir::new("native-files");
        write(&tmp.path, "tsc", "#!/bin/sh\n");
        write(&tmp.path, "tsc.cmd", "@echo off\n");
        write(&tmp.path, "tsc.bat", "@echo off\n");
        std::fs::create_dir(tmp.path.join("tsc.exe")).unwrap();
        let windows = executable_extensions(true);
        assert_eq!(
            find_executable_in_dir(&tmp.path, "tsc", windows),
            Some(tmp.path.join("tsc.cmd"))
        );
        std::fs::remove_dir(tmp.path.join("tsc.exe")).unwrap();
        write(&tmp.path, "tsc.exe", "native executable");
        assert_eq!(
            find_executable_in_dir(&tmp.path, "tsc", windows),
            Some(tmp.path.join("tsc.exe"))
        );
        assert_eq!(
            find_executable_in_dir(&tmp.path, "tsc", executable_extensions(false)),
            Some(tmp.path.join("tsc")),
            "Unix must retain its extensionless-first lookup"
        );
        std::fs::remove_file(tmp.path.join("tsc.exe")).unwrap();
        std::fs::remove_file(tmp.path.join("tsc.cmd")).unwrap();
        assert_eq!(
            find_executable_in_dir(&tmp.path, "tsc", windows),
            Some(tmp.path.join("tsc.bat"))
        );
        std::fs::remove_file(tmp.path.join("tsc.bat")).unwrap();
        assert_eq!(find_executable_in_dir(&tmp.path, "tsc", windows), None);
    }

    #[test]
    fn windows_path_lookup_skips_posix_peers_and_keeps_directory_precedence() {
        let first = TmpDir::new("first PATH entry");
        let second = TmpDir::new("second PATH entry");
        write(&first.path, "tsc", "#!/bin/sh\n");
        write(&second.path, "tsc.exe", "native executable");
        let path = env::join_paths([&first.path, &second.path]).unwrap();
        with_path(&path, || {
            assert_eq!(
                which_in_path_with_exts("tsc", executable_extensions(true)),
                Some(second.path.join("tsc.exe"))
            );
            write(&first.path, "tsc.cmd", "@echo off\n");
            assert_eq!(
                which_in_path_with_exts("tsc", executable_extensions(true)),
                Some(first.path.join("tsc.cmd")),
                "a later .exe must not outrank an earlier directory's .cmd"
            );
        });
    }
}
