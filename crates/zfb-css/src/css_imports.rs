//! Resolve a CSS entry's `@import` graph to canonicalised real file paths
//! (D2 of bug #1284 / sub-issue #1288).
//!
//! ## Why this exists
//!
//! The owned CSS pipeline needs canonical input paths for development
//! invalidation. This module resolves each authored import to its real file so
//! the dev layer can watch dependencies that are otherwise hidden by package
//! resolution. Without those paths, editing an imported file would not refresh
//! `/assets/styles.css`:
//!
//! 1. editing a transitively-imported CSS file (`@import './tokens.css';`)
//!    does not refresh `/assets/styles.css`, because no dependency edge / watch
//!    target exists for it; and
//! 2. a **workspace** dep consumed via `@import '@scope/design-system'` resolves
//!    through a `node_modules` symlink — `notify` (started recursive) does not
//!    follow symlinks, and `node_modules` is excluded anyway, so the real file
//!    is never watched.
//!
//! This module parses the `@import` graph in Rust and returns each target's
//! **canonicalised real path** ([`std::fs::canonicalize`], which follows the
//! workspace symlink to the real file). Those real paths are the watch targets
//! the dev layer registers (D4) and the Style edges the graph records.
//!
//! ## Scope (per #1286 D2)
//!
//! - Resolves `@import "..."` and `@import url(...)` targets that resolve to a
//!   file on disk: **relative** specifiers (`./`, `../`, bare-relative like
//!   `tokens.css`) against the importing file's directory, and **bare package**
//!   specifiers (`@scope/pkg`, `pkg/sub.css`) against `node_modules` (walking up
//!   from the importing file, so a workspace/pnpm layout resolves).
//! - **Recurses** into resolved CSS files so a chain
//!   `entry → a.css → b.css` surfaces both `a.css` and `b.css`.
//! - **Skips** `@import "tailwindcss"` (and `tailwindcss/...`) and other
//!   virtual/builtin specifiers that do not resolve to a real on-disk file
//!   (e.g. `@import "tw-animate-css"` with no installed file is simply dropped).
//! - Returns canonicalised real paths, de-duplicated and sorted for stable
//!   downstream ordering. The entry itself is **not** included.
//! - For package imports, the nearest installed package wins. An explicit
//!   subpath follows its `exports` map when present; otherwise it uses the
//!   physical path. Bare packages retain the CSS entry lookup below.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lightningcss::bundler::{Bundler, ResolveResult, SourceProvider};
use lightningcss::rules::CssRule;
use lightningcss::stylesheet::{ParserOptions, PrinterOptions, StyleSheet};
use oxc_resolver::{ResolveContext, ResolveError as OxcResolveError, ResolveOptions, Resolver};

use crate::url_attribution::{rewrite_package_urls_for_source, PackageUrlResolver};
use crate::{CssInputDependency, CssInputDependencyKind, PackageUrlAsset};

/// A flattened authored stylesheet with its package URL companions and inputs.
#[derive(Debug, Clone)]
pub struct AuthoredCssBundle {
    pub css: String,
    pub companions: Vec<PackageUrlAsset>,
    pub input_dependencies: Vec<CssInputDependency>,
}

/// Specifiers that name Tailwind's own virtual entry — never an on-disk file
/// zfb should resolve or watch.
fn is_virtual_specifier(spec: &str) -> bool {
    spec == "tailwindcss" || spec.starts_with("tailwindcss/")
}

/// Resolve the transitive `@import` graph rooted at `entry`, returning the
/// canonicalised real paths of every imported CSS file that resolves to a file
/// on disk.
///
/// `entry` is the CSS entry file (e.g. the consumer's authored global
/// stylesheet). It is read from disk; a missing/unreadable entry yields an
/// empty set. The entry path itself is never included in the result.
///
/// `project_root` anchors `node_modules` lookups when the importing file lives
/// outside the project tree (a canonicalised symlink target); the per-file
/// upward walk from each importer is the primary mechanism and covers the
/// in-repo and pnpm/workspace cases.
pub fn resolve_css_imports(entry: &Path, project_root: &Path) -> Vec<PathBuf> {
    let mut seen_real: BTreeSet<PathBuf> = BTreeSet::new();
    let mut out: BTreeSet<PathBuf> = BTreeSet::new();

    // Seed the walk with the entry's own real path so a self-referential
    // `@import` cycle terminates. The entry is excluded from `out`.
    let entry_real = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    seen_real.insert(entry_real.clone());

    let mut stack: Vec<PathBuf> = vec![entry_real];
    while let Some(importer_real) = stack.pop() {
        let text = match zfb_types::text::read_text(&importer_real) {
            Ok(t) => t,
            Err(_) => continue,
        };
        for spec in extract_import_specifiers(&text) {
            if is_virtual_specifier(&spec) {
                continue;
            }
            let Ok(resolved) = resolve_one(&importer_real, &spec, project_root) else {
                // Watch discovery skips unresolved imports; authored bundling
                // reports the reason through its source-provider error.
                continue;
            };
            let real = match std::fs::canonicalize(&resolved.path) {
                Ok(r) => r,
                Err(_) => continue,
            };
            if seen_real.insert(real.clone()) {
                out.insert(real.clone());
                stack.push(real);
            }
        }
    }

    out.into_iter().collect()
}

/// Resolve a single `@import` specifier against the importing file.
///
/// Relative specifiers (`./`, `../`, or a bare-relative filename like
/// `tokens.css`) resolve against the importer's directory. Package specifiers
/// (`@scope/pkg`, `pkg/sub.css`) resolve against the nearest `node_modules`
/// walking up from the importer. Bare packages use the package's
/// `package.json` `style`/`exports`/`main` CSS entry, then `index.css`.
fn missing_relative_css_display(importer_dir: &Path, spec: &str, project_root: &Path) -> String {
    let dir = zfb_types::project_relative_posix_string(importer_dir, project_root);
    if dir == "." {
        spec.replace('\\', "/")
    } else {
        format!("{dir}/{}", spec.replace('\\', "/"))
    }
}

fn resolve_one(
    importer_real: &Path,
    spec: &str,
    project_root: &Path,
) -> Result<ResolvedCssImport, ImportResolutionError> {
    let importer_dir = importer_real.parent().unwrap_or(Path::new("."));

    if is_relative_specifier(spec) {
        let candidate = importer_dir.join(spec);
        let path = file_or_css_index(&candidate).ok_or_else(|| {
            ImportResolutionError::RelativePathMissing(missing_relative_css_display(
                importer_dir,
                spec,
                project_root,
            ))
        })?;
        return Ok(ResolvedCssImport {
            path,
            package_manifest: None,
        });
    }

    // Bare package specifier — walk up looking for node_modules.
    Ok(resolve_package_specifier(importer_dir, project_root, spec)?)
}

#[derive(Debug)]
struct ResolvedCssImport {
    path: PathBuf,
    /// Manifest whose `exports` entry selected `path`, if any.
    package_manifest: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
enum ImportResolutionError {
    #[error("relative CSS file {0:?} does not exist")]
    RelativePathMissing(String),
    #[error(transparent)]
    Package(#[from] PackageResolutionError),
}

#[derive(Debug, thiserror::Error)]
enum PackageResolutionError {
    #[error("package {0:?} is not installed")]
    NotInstalled(String),
    #[error("package {package:?} exports does not expose {subpath:?}")]
    ExportNotExposed { package: String, subpath: String },
    #[error("export {subpath:?} of package {package:?} is null (blocked by the package)")]
    ExportBlocked { package: String, subpath: String },
    #[error("export {subpath:?} of package {package:?} resolved to non-CSS target {target:?}")]
    NonCssExport {
        package: String,
        subpath: String,
        target: String,
    },
    #[error("export target escapes the package")]
    ExportTargetEscapesPackage,
    #[error("package.json of {0:?} is malformed")]
    MalformedPackageJson(String),
    #[error("export {subpath:?} of package {package:?} targets missing file {target:?}")]
    MissingExportTarget {
        package: String,
        subpath: String,
        target: String,
    },
    #[error(
        "physical path {subpath:?} of package {package:?} is missing (package has no exports)"
    )]
    MissingPhysicalPath { package: String, subpath: String },
    #[error("package {0:?} has no CSS entry point")]
    MissingCssEntry(String),
}

fn read_package_manifest(
    pkg_root: &Path,
    package: &str,
) -> Result<Option<serde_json::Value>, PackageResolutionError> {
    let path = pkg_root.join("package.json");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(PackageResolutionError::MalformedPackageJson(
                package.to_string(),
            ))
        }
    };
    let json_bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let json: serde_json::Value = serde_json::from_slice(json_bytes)
        .map_err(|_| PackageResolutionError::MalformedPackageJson(package.to_string()))?;
    if !json.is_object() {
        return Err(PackageResolutionError::MalformedPackageJson(
            package.to_string(),
        ));
    }
    Ok(Some(json))
}

/// A CSS parse or `@import` failure at an authored file position.
#[derive(Debug, Clone)]
pub struct CssSourceError {
    /// The stylesheet that holds the mistake.
    pub file: PathBuf,
    /// 1-based line.
    pub line: usize,
    /// 1-based column.
    pub column: usize,
    /// The reason, without the position.
    pub message: String,
}

impl std::fmt::Display for CssSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}:{}: {}",
            self.file.display(),
            self.line,
            self.column,
            self.message
        )
    }
}

impl std::error::Error for CssSourceError {}

fn css_bundle_error(
    entry: &Path,
    error: lightningcss::error::Error<
        lightningcss::bundler::BundleErrorKind<'_, AuthoredCssSourceError>,
    >,
) -> anyhow::Error {
    if let lightningcss::bundler::BundleErrorKind::ResolverError(
        AuthoredCssSourceError::Prepare { path, .. },
    ) = &error.kind
    {
        if let Some(located) = parse_failure_at(path) {
            return anyhow::Error::new(located);
        }
    }
    if let lightningcss::bundler::BundleErrorKind::ResolverError(
        AuthoredCssSourceError::Unclosed { error, .. },
    ) = &error.kind
    {
        return anyhow::Error::new(error.clone());
    }
    let message = error.kind.to_string();
    let Some(loc) = error.loc else {
        return anyhow::anyhow!(
            "failed to parse or bundle authored CSS at {}: {message}",
            entry.display()
        );
    };
    let file = PathBuf::from(&loc.filename);
    // Lightning CSS counts lines from 0. An unresolved `@import` is reported
    // at the start of the importing file; point at the import instead.
    let (line, column) = import_position(&file, &message)
        .unwrap_or((loc.line as usize + 1, loc.column.max(1) as usize));
    anyhow::Error::new(CssSourceError {
        file,
        line,
        column,
        message,
    })
}

/// Re-parse `file` to locate its syntax error. `None` when it parses, or
/// when hoisting external imports moved its lines (the position would be
/// of the rewritten text).
fn parse_failure_at(file: &Path) -> Option<CssSourceError> {
    let css = zfb_types::text::read_text(file).ok()?;
    let hoisted = crate::pipeline::hoist_external_imports(&css);
    if hoisted != css {
        return None;
    }
    let error = StyleSheet::parse(&css, ParserOptions::default()).err()?;
    let loc = error.loc?;
    Some(CssSourceError {
        file: file.to_path_buf(),
        line: loc.line as usize + 1,
        column: loc.column.max(1) as usize,
        message: error.kind.to_string(),
    })
}

/// The 1-based position of the `@import` whose quoted specifier `message`
/// names, when `message` is about an import.
fn import_position(file: &Path, message: &str) -> Option<(usize, usize)> {
    if !message.contains("import") {
        return None;
    }
    let source = zfb_types::text::read_text(file).ok()?;
    let specifier = message.split('"').nth(1)?;
    source.lines().enumerate().find_map(|(index, line)| {
        let at = line.find("@import")?;
        line[at..]
            .contains(&format!("\"{specifier}\""))
            .then_some((index + 1, at + 1))
            .or_else(|| {
                line[at..]
                    .contains(&format!("'{specifier}'"))
                    .then_some((index + 1, at + 1))
            })
    })
}

/// Bundle every resolvable local/package `@import` in authored CSS while
/// preserving URL-like imports for the pipeline's external-import hoist.
pub fn bundle_authored_css(
    entry: &Path,
    project_root: &Path,
    authored_css: &str,
) -> anyhow::Result<String> {
    // R10 (#5277): a BOM glued itself to the first selector.
    let authored_css = zfb_types::text::strip_bom(authored_css);
    crate::unclosed_block::check_unclosed_block(entry, authored_css)?;
    let entry_real = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    let import_ordered =
        order_authored_imports(authored_css).map_err(|error| match parse_failure_at(entry) {
            Some(located) => anyhow::Error::new(located),
            None => anyhow::anyhow!(
                "failed to prepare authored CSS imports at {}: {error}",
                entry.display()
            ),
        })?;
    let provider = AuthoredCssSourceProvider::new(&entry_real, project_root, &import_ordered);
    let mut bundler = Bundler::new(&provider, None, ParserOptions::default());
    let stylesheet = bundler
        .bundle(&entry_real)
        .map_err(|error| css_bundle_error(entry, error))?;
    stylesheet
        .to_css(PrinterOptions::default())
        .map_err(|error| {
            anyhow::anyhow!(
                "failed to print bundled authored CSS at {}: {error}",
                entry.display()
            )
        })
        .map(|result| result.code)
}

/// Bundle authored CSS and resolve package-owned relative URLs against the
/// canonical stylesheet that declared them, before Lightning CSS flattens it.
pub fn bundle_authored_css_with_assets(
    entry: &Path,
    project_root: &Path,
    authored_css: &str,
) -> anyhow::Result<AuthoredCssBundle> {
    // R10 (#5277): a BOM glued itself to the first selector.
    let authored_css = zfb_types::text::strip_bom(authored_css);
    crate::unclosed_block::check_unclosed_block(entry, authored_css)?;
    let entry_real = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    reject_forbidden_imports(authored_css, &entry_real)?;
    let import_ordered =
        order_authored_imports(authored_css).map_err(|error| match parse_failure_at(entry) {
            Some(located) => anyhow::Error::new(located),
            None => anyhow::anyhow!(
                "failed to prepare authored CSS imports at {}: {error}",
                entry.display()
            ),
        })?;
    let provider =
        AuthoredCssSourceProvider::new_with_assets(&entry_real, project_root, &import_ordered);
    let mut bundler = Bundler::new(&provider, None, ParserOptions::default());
    let stylesheet = bundler
        .bundle(&entry_real)
        .map_err(|error| css_bundle_error(entry, error))?;
    let css = stylesheet
        .to_css(PrinterOptions::default())
        .map_err(|error| {
            anyhow::anyhow!(
                "failed to print bundled authored CSS at {}: {error}",
                entry.display()
            )
        })?
        .code;
    let state = provider.assets.as_ref().unwrap().lock().unwrap();
    let mut input_dependencies: Vec<_> = state
        .stylesheets
        .iter()
        .map(|path| CssInputDependency {
            path: path.clone(),
            kind: CssInputDependencyKind::Stylesheet,
        })
        .collect();
    input_dependencies.extend(
        state
            .resolver
            .asset_paths
            .iter()
            .map(|path| CssInputDependency {
                path: path.clone(),
                kind: CssInputDependencyKind::Asset,
            }),
    );
    input_dependencies.extend(
        state
            .package_manifests
            .iter()
            .map(|path| CssInputDependency {
                path: path.clone(),
                kind: CssInputDependencyKind::PackageManifest,
            }),
    );
    Ok(AuthoredCssBundle {
        css,
        companions: state.resolver.companions.clone(),
        input_dependencies,
    })
}

#[derive(Debug, thiserror::Error)]
enum AuthoredCssSourceError {
    #[error("failed to resolve authored CSS import {specifier:?} from {origin}: {reason}")]
    Resolve {
        origin: String,
        specifier: String,
        reason: String,
    },
    #[error(
        "failed to canonicalize authored CSS import {specifier:?} from {origin} at {path}: {source}"
    )]
    Canonicalize {
        origin: PathBuf,
        specifier: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "failed to canonicalize package manifest for authored CSS import {specifier:?} from {origin} at {path}: {source}"
    )]
    ManifestCanonicalize {
        origin: PathBuf,
        specifier: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to read authored CSS import {specifier:?} from {origin} at {path}: {source}")]
    Read {
        origin: PathBuf,
        specifier: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "failed to prepare authored CSS import {specifier:?} from {origin} at {path}: {message}"
    )]
    Prepare {
        origin: PathBuf,
        specifier: String,
        path: PathBuf,
        message: String,
    },
    #[error("in authored CSS import {specifier:?} from {origin}: {error}")]
    Unclosed {
        origin: PathBuf,
        specifier: String,
        error: CssSourceError,
    },
    #[error("failed to attribute authored CSS assets at {path}: {message}")]
    Assets { path: PathBuf, message: String },
}

#[derive(Default)]
struct AssetAwareState {
    resolver: PackageUrlResolver,
    stylesheets: BTreeSet<PathBuf>,
    package_manifests: BTreeSet<PathBuf>,
}

struct AuthoredCssSourceProvider<'a> {
    entry: PathBuf,
    project_root: &'a Path,
    authored_css: &'a str,
    imported_sources: Mutex<Vec<*mut String>>,
    import_contexts: Mutex<HashMap<PathBuf, (PathBuf, String)>>,
    assets: Option<Mutex<AssetAwareState>>,
}

impl<'a> AuthoredCssSourceProvider<'a> {
    fn new(entry: &Path, project_root: &'a Path, authored_css: &'a str) -> Self {
        Self {
            entry: entry.to_path_buf(),
            project_root,
            authored_css,
            imported_sources: Mutex::new(Vec::new()),
            import_contexts: Mutex::new(HashMap::new()),
            assets: None,
        }
    }

    fn new_with_assets(entry: &Path, project_root: &'a Path, authored_css: &'a str) -> Self {
        let mut provider = Self::new(entry, project_root, authored_css);
        provider.assets = Some(Mutex::new(AssetAwareState::default()));
        provider
    }

    fn prepare_assets(
        &self,
        file: &Path,
        source: String,
    ) -> Result<String, AuthoredCssSourceError> {
        let Some(assets) = &self.assets else {
            return Ok(source);
        };
        reject_forbidden_imports(&source, file).map_err(|error| {
            AuthoredCssSourceError::Assets {
                path: file.to_path_buf(),
                message: error.to_string(),
            }
        })?;
        let mut state = assets.lock().unwrap();
        let rewritten = rewrite_package_urls_for_source(&source, file, &mut state.resolver)
            .map_err(|error| AuthoredCssSourceError::Assets {
                path: file.to_path_buf(),
                message: error.to_string(),
            })?;
        state.stylesheets.insert(file.to_path_buf());
        Ok(rewritten)
    }

    fn retain_source(&self, source: String) -> &str {
        let ptr = Box::into_raw(Box::new(source));
        self.imported_sources.lock().unwrap().push(ptr);
        // SAFETY: the box remains owned by imported_sources until the
        // provider is dropped after the bundler releases its references.
        unsafe { &*ptr }
    }
}

// Imported strings are heap-allocated and retained until the provider is
// dropped, matching lightningcss's FileProvider lifetime strategy.
unsafe impl Send for AuthoredCssSourceProvider<'_> {}
unsafe impl Sync for AuthoredCssSourceProvider<'_> {}

impl SourceProvider for AuthoredCssSourceProvider<'_> {
    type Error = AuthoredCssSourceError;

    fn read<'a>(&'a self, file: &Path) -> Result<&'a str, Self::Error> {
        if file == self.entry {
            if self.assets.is_none() {
                return Ok(self.authored_css);
            }
            let source = self.prepare_assets(file, self.authored_css.to_string())?;
            return Ok(self.retain_source(source));
        }

        let (origin, specifier) = self
            .import_contexts
            .lock()
            .unwrap()
            .get(file)
            .cloned()
            .unwrap_or_else(|| (file.to_path_buf(), file.display().to_string()));
        let source =
            zfb_types::text::read_text(file).map_err(|source| AuthoredCssSourceError::Read {
                origin: origin.clone(),
                specifier: specifier.clone(),
                path: file.to_path_buf(),
                source,
            })?;
        crate::unclosed_block::check_unclosed_block(file, &source).map_err(|error| {
            AuthoredCssSourceError::Unclosed {
                origin: origin.clone(),
                specifier: specifier.clone(),
                error,
            }
        })?;
        let source =
            order_authored_imports(&source).map_err(|message| AuthoredCssSourceError::Prepare {
                origin,
                specifier,
                path: file.to_path_buf(),
                message,
            })?;
        let source = self.prepare_assets(file, source)?;
        Ok(self.retain_source(source))
    }

    fn resolve(
        &self,
        specifier: &str,
        originating_file: &Path,
    ) -> Result<ResolveResult, Self::Error> {
        if is_external_import(specifier) {
            return Ok(ResolveResult::External(specifier.to_string()));
        }

        let resolved =
            resolve_one(originating_file, specifier, self.project_root).map_err(|error| {
                AuthoredCssSourceError::Resolve {
                    origin: zfb_types::project_relative_posix_string(
                        originating_file,
                        self.project_root,
                    ),
                    specifier: specifier.to_string(),
                    reason: error.to_string(),
                }
            })?;
        let ResolvedCssImport {
            path: resolved_path,
            package_manifest,
        } = resolved;
        let real = std::fs::canonicalize(&resolved_path).map_err(|source| {
            AuthoredCssSourceError::Canonicalize {
                origin: originating_file.to_path_buf(),
                specifier: specifier.to_string(),
                path: resolved_path,
                source,
            }
        })?;
        if let (Some(assets), Some(manifest)) = (&self.assets, package_manifest) {
            let manifest = std::fs::canonicalize(&manifest).map_err(|source| {
                AuthoredCssSourceError::ManifestCanonicalize {
                    origin: originating_file.to_path_buf(),
                    specifier: specifier.to_string(),
                    path: manifest,
                    source,
                }
            })?;
            assets.lock().unwrap().package_manifests.insert(manifest);
        }
        self.import_contexts.lock().unwrap().insert(
            real.clone(),
            (originating_file.to_path_buf(), specifier.to_string()),
        );
        Ok(ResolveResult::File(real))
    }
}

impl Drop for AuthoredCssSourceProvider<'_> {
    fn drop(&mut self) {
        for ptr in self.imported_sources.lock().unwrap().drain(..) {
            // SAFETY: each pointer came from one `Box::into_raw` call in
            // `read`, is stored exactly once, and is freed exactly here.
            drop(unsafe { Box::from_raw(ptr) });
        }
    }
}

/// Inspect parsed import rules so comments, strings, and escaped specifiers
/// cannot impersonate or conceal an active Tailwind import.
fn reject_forbidden_imports(css: &str, source: &Path) -> anyhow::Result<()> {
    let prepared = crate::pipeline::hoist_external_imports(css);
    let stylesheet = StyleSheet::parse(&prepared, ParserOptions::default()).map_err(|error| {
        match parse_failure_at(source) {
            Some(located) => anyhow::Error::new(located),
            None => anyhow::anyhow!(
                "failed to inspect authored CSS imports at {}: {error}",
                source.display()
            ),
        }
    })?;
    let forbidden: Vec<_> = stylesheet
        .rules
        .0
        .iter()
        .filter_map(|rule| match rule {
            CssRule::Import(import) if is_virtual_specifier(import.url.as_ref()) => Some(format!(
                "ZW009: forbidden @import {:?} in {}",
                import.url.as_ref(),
                source.display()
            )),
            _ => None,
        })
        .collect();
    if forbidden.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "{}; see /docs/zudo-wind/coming-from-tailwind/",
            forbidden.join("\n")
        ))
    }
}

fn is_external_import(specifier: &str) -> bool {
    if specifier.starts_with('/') {
        return true;
    }
    let mut chars = specifier.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars
            .take_while(|character| *character != ':')
            .all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
            })
        && specifier.find(':').is_some_and(|colon| {
            colon > 0 && specifier[..colon].bytes().all(|byte| byte.is_ascii())
        })
}

fn order_authored_imports(css: &str) -> Result<String, String> {
    // lightningcss correctly rejects imports below style rules. The existing
    // pipeline contract accepts top-level imports in any authored position,
    // so establish its spec-valid hoisted order before parsing.
    let hoisted = crate::pipeline::hoist_external_imports(css);
    let mut stylesheet =
        StyleSheet::parse(&hoisted, ParserOptions::default()).map_err(|error| error.to_string())?;

    // Bundler requires preserved external imports to precede imports it will
    // inline into rules. Reorder only the import nodes, retaining relative
    // order within the external and local groups and leaving all other rules
    // (including layer-order statements) in place.
    let import_indices: Vec<usize> = stylesheet
        .rules
        .0
        .iter()
        .enumerate()
        .filter_map(|(index, rule)| matches!(rule, CssRule::Import(_)).then_some(index))
        .collect();
    let mut imports: Vec<CssRule<'_>> = import_indices
        .iter()
        .map(|&index| std::mem::replace(&mut stylesheet.rules.0[index], CssRule::Ignored))
        .collect();
    imports.sort_by_key(|rule| match rule {
        CssRule::Import(import) if is_external_import(import.url.as_ref()) => 0,
        CssRule::Import(_) => 1,
        _ => unreachable!("only import rules were collected"),
    });
    for (index, rule) in import_indices.into_iter().zip(imports) {
        stylesheet.rules.0[index] = rule;
    }

    stylesheet
        .to_css(PrinterOptions::default())
        .map(|result| result.code)
        .map_err(|error| error.to_string())
}

/// A relative specifier resolves against the importing file's directory.
/// Anything that is not an absolute path and not a bare package name (no
/// leading `@scope` / `pkg` form) is treated as relative — including a plain
/// `tokens.css` next to the importer.
fn is_relative_specifier(spec: &str) -> bool {
    spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') || {
        // A bare token with a CSS-ish extension and no path separator that
        // does NOT look like a package (no `@scope`) is treated as relative
        // (e.g. `theme.css`). A token like `design-system` with no extension
        // is treated as a package specifier.
        !spec.starts_with('@') && spec.contains('.') && !spec.contains('/')
    }
}

/// Resolve a package specifier (`@scope/pkg`, `pkg`, `pkg/sub.css`) against the
/// nearest installed package, walking up from `start_dir` and finally
/// trying `project_root/node_modules`.
fn resolve_package_specifier(
    start_dir: &Path,
    project_root: &Path,
    spec: &str,
) -> Result<ResolvedCssImport, PackageResolutionError> {
    let (pkg_name, subpath) = split_package_specifier(spec)
        .ok_or_else(|| PackageResolutionError::NotInstalled(spec.to_string()))?;

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let mut dir = Some(start_dir);
    while let Some(d) = dir {
        search_dirs.push(d.join("node_modules"));
        dir = d.parent();
    }
    search_dirs.push(project_root.join("node_modules"));

    for nm in &search_dirs {
        let pkg_root = nm.join(&pkg_name);
        if !pkg_root.is_dir() {
            continue;
        }
        let manifest = read_package_manifest(&pkg_root, &pkg_name)?;
        // The first installed package owns this name, even when its requested
        // subpath cannot be resolved. Never use another installed version.
        if let Some(sub) = &subpath {
            let exported_subpath = format!("./{sub}");
            if let Some(json) = manifest
                .as_ref()
                .filter(|json| json.get("exports").is_some())
            {
                let path = resolve_exported_css_subpath(
                    nm,
                    &pkg_root,
                    &pkg_name,
                    &exported_subpath,
                    spec,
                    json,
                )?;
                return Ok(ResolvedCssImport {
                    path,
                    package_manifest: Some(pkg_root.join("package.json")),
                });
            }
            let path = file_or_css_index(&pkg_root.join(sub)).ok_or({
                PackageResolutionError::MissingPhysicalPath {
                    package: pkg_name,
                    subpath: exported_subpath,
                }
            })?;
            return Ok(ResolvedCssImport {
                path,
                package_manifest: None,
            });
        }
        // Bare package — consult package.json for a CSS entry, then index.css.
        if let Some(entry) = manifest
            .as_ref()
            .and_then(|json| package_css_entry(&pkg_root, json))
        {
            return Ok(ResolvedCssImport {
                path: entry.path,
                package_manifest: entry.uses_exports.then(|| pkg_root.join("package.json")),
            });
        }
        let path = file_or_css_index(&pkg_root)
            .ok_or(PackageResolutionError::MissingCssEntry(pkg_name))?;
        return Ok(ResolvedCssImport {
            path,
            package_manifest: None,
        });
    }
    Err(PackageResolutionError::NotInstalled(pkg_name))
}

/// Let oxc apply Node's ordered conditions, patterns, null blocks, and array
/// target validation. Constructing it here also avoids stale dev-server state
/// after a package.json edit.
fn resolve_exported_css_subpath(
    nm: &Path,
    pkg_root: &Path,
    package: &str,
    subpath: &str,
    spec: &str,
    manifest: &serde_json::Value,
) -> Result<PathBuf, PackageResolutionError> {
    let anchor = nm
        .parent()
        .ok_or_else(|| PackageResolutionError::ExportNotExposed {
            package: package.to_string(),
            subpath: subpath.to_string(),
        })?;
    let resolver = Resolver::new(ResolveOptions {
        condition_names: vec!["style".into(), "default".into()],
        extensions: vec![],
        main_fields: vec![],
        main_files: vec![],
        ..ResolveOptions::default()
    });
    let selected_root = std::fs::canonicalize(pkg_root).unwrap_or_else(|_| pkg_root.to_path_buf());
    let mut context = ResolveContext::default();
    let resolution = resolver
        .resolve_with_context(anchor, spec, None, &mut context)
        .map_err(|error| {
            classify_export_resolution_error(error, &context, pkg_root, package, subpath, manifest)
        })?;
    let path = resolution.path();
    // Check the resolved real path before consulting its package.json. An
    // exported symlink can point outside the selected package, where the
    // resolver may report the symlink target's nearest manifest instead.
    let real =
        std::fs::canonicalize(path).map_err(|_| PackageResolutionError::MissingExportTarget {
            package: package.to_string(),
            subpath: subpath.to_string(),
            target: export_target_for_path(path, &selected_root),
        })?;
    if !real.starts_with(&selected_root) {
        return Err(PackageResolutionError::ExportTargetEscapesPackage);
    }
    let Some(package_json) = resolution.package_json() else {
        return Err(PackageResolutionError::ExportNotExposed {
            package: package.to_string(),
            subpath: subpath.to_string(),
        });
    };
    let resolved_root = std::fs::canonicalize(package_json.directory())
        .unwrap_or_else(|_| package_json.directory().to_path_buf());
    if resolved_root != selected_root {
        return Err(PackageResolutionError::ExportNotExposed {
            package: package.to_string(),
            subpath: subpath.to_string(),
        });
    }
    if !real.is_file() {
        return Err(PackageResolutionError::MissingExportTarget {
            package: package.to_string(),
            subpath: subpath.to_string(),
            target: export_target_for_path(path, &selected_root),
        });
    }
    if path.extension().is_none_or(|ext| ext != "css") {
        return Err(PackageResolutionError::NonCssExport {
            package: package.to_string(),
            subpath: subpath.to_string(),
            // Both paths are canonical: Windows verbatim prefixes must agree.
            target: export_target_for_path(&real, &selected_root),
        });
    }
    Ok(path.to_path_buf())
}

fn classify_export_resolution_error(
    error: OxcResolveError,
    context: &ResolveContext,
    package_root: &Path,
    package: &str,
    subpath: &str,
    manifest: &serde_json::Value,
) -> PackageResolutionError {
    match error {
        OxcResolveError::PackagePathNotExported { .. } => {
            if selected_export_is_null(manifest, subpath) {
                PackageResolutionError::ExportBlocked {
                    package: package.to_string(),
                    subpath: subpath.to_string(),
                }
            } else {
                PackageResolutionError::ExportNotExposed {
                    package: package.to_string(),
                    subpath: subpath.to_string(),
                }
            }
        }
        OxcResolveError::InvalidPackageTarget(target, _, _) => {
            if export_target_escapes_package(&target) {
                PackageResolutionError::ExportTargetEscapesPackage
            } else {
                PackageResolutionError::ExportNotExposed {
                    package: package.to_string(),
                    subpath: subpath.to_string(),
                }
            }
        }
        OxcResolveError::InvalidPackageConfig(_)
        | OxcResolveError::InvalidPackageConfigDefault(_)
        | OxcResolveError::InvalidPackageConfigDirectory(_) => {
            PackageResolutionError::MalformedPackageJson(package.to_string())
        }
        OxcResolveError::Json(_) => {
            PackageResolutionError::MalformedPackageJson(package.to_string())
        }
        OxcResolveError::NotFound(_) => {
            if let Some(target) = missing_export_target(context, package_root) {
                PackageResolutionError::MissingExportTarget {
                    package: package.to_string(),
                    subpath: subpath.to_string(),
                    target,
                }
            } else {
                PackageResolutionError::ExportNotExposed {
                    package: package.to_string(),
                    subpath: subpath.to_string(),
                }
            }
        }
        _ => PackageResolutionError::ExportNotExposed {
            package: package.to_string(),
            subpath: subpath.to_string(),
        },
    }
}

fn missing_export_target(context: &ResolveContext, package_root: &Path) -> Option<String> {
    let canonical_root = std::fs::canonicalize(package_root).ok();
    let mut targets: Vec<_> = context
        .missing_dependencies
        .iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(package_root).ok().or_else(|| {
                canonical_root
                    .as_deref()
                    .and_then(|root| path.strip_prefix(root).ok())
            })?;
            Some(format!(
                "./{}",
                relative.to_string_lossy().replace('\\', "/")
            ))
        })
        .collect();
    targets.sort_by_key(String::len);
    targets.into_iter().next()
}

fn export_target_for_path(path: &Path, package_root: &Path) -> String {
    let target = path
        .strip_prefix(package_root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| path.to_path_buf());
    let target = target.to_string_lossy().replace('\\', "/");
    if target.starts_with('/') || target.contains(":/") {
        target
    } else {
        format!("./{target}")
    }
}

fn export_target_escapes_package(target: &str) -> bool {
    let target = target.replace('\\', "/");
    let Some(relative) = target.strip_prefix("./") else {
        return target.starts_with("../") || target.starts_with('/');
    };
    let mut depth = 0usize;
    for component in relative.split('/') {
        match component {
            "" | "." => {}
            ".." if depth == 0 => return true,
            ".." => depth -= 1,
            _ => depth += 1,
        }
    }
    false
}

fn selected_export_is_null(manifest: &serde_json::Value, subpath: &str) -> bool {
    manifest
        .get("exports")
        .and_then(serde_json::Value::as_object)
        .and_then(|exports| exports.get(subpath))
        .is_some_and(serde_json::Value::is_null)
}

/// Split a package specifier into `(package_name, optional_subpath)`.
/// `@scope/pkg/sub.css` → (`@scope/pkg`, `sub.css`); `pkg/sub` → (`pkg`,
/// `sub`); `pkg` → (`pkg`, None).
fn split_package_specifier(spec: &str) -> Option<(String, Option<String>)> {
    if spec.is_empty() {
        return None;
    }
    let parts: Vec<&str> = spec
        .splitn(if spec.starts_with('@') { 3 } else { 2 }, '/')
        .collect();
    if spec.starts_with('@') {
        match parts.as_slice() {
            [scope, pkg] => Some((format!("{scope}/{pkg}"), None)),
            [scope, pkg, sub] => Some((format!("{scope}/{pkg}"), Some((*sub).to_string()))),
            _ => None,
        }
    } else {
        match parts.as_slice() {
            [pkg] => Some(((*pkg).to_string(), None)),
            [pkg, sub] => Some(((*pkg).to_string(), Some((*sub).to_string()))),
            _ => None,
        }
    }
}

/// Resolved CSS entry and whether the `exports` field selected it.
struct PackageCssEntry {
    path: PathBuf,
    uses_exports: bool,
}

/// Read a package's `package.json` and return the CSS entry it advertises, in
/// precedence order: `style`, an `exports` map's `"."` → `style`/`default` CSS
/// value, then `main` when it points at a `.css` file. The caller canonicalises
/// the selected stylesheet and any manifest used by `exports`.
fn package_css_entry(pkg_root: &Path, json: &serde_json::Value) -> Option<PackageCssEntry> {
    if let Some(style) = json.get("style").and_then(|v| v.as_str()) {
        if let Some(hit) = file_or_css_index(&pkg_root.join(style)) {
            return Some(PackageCssEntry {
                path: hit,
                uses_exports: false,
            });
        }
    }
    if let Some(entry) = exports_css_entry(json.get("exports")) {
        if let Some(hit) = file_or_css_index(&pkg_root.join(entry)) {
            return Some(PackageCssEntry {
                path: hit,
                uses_exports: true,
            });
        }
    }
    if let Some(main) = json.get("main").and_then(|v| v.as_str()) {
        if main.ends_with(".css") {
            if let Some(hit) = file_or_css_index(&pkg_root.join(main)) {
                return Some(PackageCssEntry {
                    path: hit,
                    uses_exports: false,
                });
            }
        }
    }
    None
}

/// Extract a CSS-looking target from an `exports` field's root (`"."`) entry.
/// Handles a bare string export, and a conditions object with `style` /
/// `default` keys.
fn exports_css_entry(exports: Option<&serde_json::Value>) -> Option<String> {
    let exports = exports?;
    let root = match exports {
        serde_json::Value::String(s) => return ends_with_css(s),
        // `exports."."` when present, else treat the object itself as the
        // condition map (some packages put conditions at the top level).
        serde_json::Value::Object(map) => map.get(".").unwrap_or(exports),
        _ => return None,
    };
    match root {
        serde_json::Value::String(s) => ends_with_css(s),
        serde_json::Value::Object(map) => map
            .get("style")
            .or_else(|| map.get("default"))
            .and_then(|v| v.as_str())
            .and_then(ends_with_css),
        _ => None,
    }
}

fn ends_with_css(s: &str) -> Option<String> {
    if s.ends_with(".css") {
        Some(s.to_string())
    } else {
        None
    }
}

/// Return `candidate` if it is an existing file; if it is a directory, try
/// `<candidate>/index.css`. Returns `None` when nothing on disk matches.
fn file_or_css_index(candidate: &Path) -> Option<PathBuf> {
    if candidate.is_file() {
        return Some(candidate.to_path_buf());
    }
    if candidate.is_dir() {
        let idx = candidate.join("index.css");
        if idx.is_file() {
            return Some(idx);
        }
    }
    None
}

/// Extract every `@import` target specifier from CSS text.
///
/// Recognises both `@import "target";` / `@import 'target';` and
/// `@import url("target");` / `@import url(target);`. Comment- and
/// string-aware enough for real stylesheets: block comments (`/* … */`) are
/// stripped before scanning, and a media-query / layer suffix after the target
/// (`@import "x.css" screen;`) is ignored because we stop at the target token.
fn extract_import_specifiers(css: &str) -> Vec<String> {
    let without_comments = strip_block_comments(css);
    let mut out: Vec<String> = Vec::new();
    let bytes = without_comments.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Find the next `@import`. Compare on raw bytes (case-insensitive) rather
        // than slicing the `&str` + allocating a lowercased suffix: the suffix-copy
        // form was O(n^2) on `@`-dense files, and slicing `without_comments[i..]`
        // can panic if a stray non-ASCII byte leaves `i` mid-codepoint.
        if bytes[i] == b'@' && ascii_ci_starts_with(bytes, i, b"@import") {
            let mut j = i + "@import".len();
            // Skip whitespace.
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Optional `url(`.
            if ascii_ci_starts_with(bytes, j, b"url(") {
                j += "url(".len();
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
            }
            if let Some((spec, next)) = read_target(&without_comments, j) {
                if !spec.is_empty() {
                    out.push(spec);
                }
                i = next;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Read an `@import` target starting at byte offset `start`. Handles a quoted
/// target (`"x"` / `'x'`) or a bare `url(x)` target. Returns the target string
/// and the offset just past it.
fn read_target(css: &str, start: usize) -> Option<(String, usize)> {
    let bytes = css.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let q = bytes[start];
    if q == b'"' || q == b'\'' {
        let mut k = start + 1;
        let s = k;
        while k < bytes.len() && bytes[k] != q {
            k += 1;
        }
        if k >= bytes.len() {
            return None;
        }
        return Some((css[s..k].to_string(), k + 1));
    }
    // Bare `url(target)` form (no quotes) — read until `)` or whitespace.
    let s = start;
    let mut k = start;
    while k < bytes.len() && bytes[k] != b')' && !bytes[k].is_ascii_whitespace() && bytes[k] != b';'
    {
        k += 1;
    }
    if k == s {
        return None;
    }
    Some((css[s..k].trim().to_string(), k))
}

/// ASCII case-insensitive `starts_with` at byte offset `at`, operating purely on
/// bytes so it never allocates and never slices on a char boundary.
fn ascii_ci_starts_with(bytes: &[u8], at: usize, needle: &[u8]) -> bool {
    bytes.len() >= at + needle.len() && bytes[at..at + needle.len()].eq_ignore_ascii_case(needle)
}

/// Strip `/* … */` block comments, replacing each with a single space so byte
/// adjacency that mattered (e.g. `@import/* x */"y"`) does not glue tokens.
///
/// Copies non-comment bytes verbatim into a byte buffer rather than
/// `out.push(byte as char)` — the latter reinterprets every UTF-8 continuation
/// byte (>=0x80) as a Latin-1 code point, corrupting non-ASCII CSS and shifting
/// the byte offsets the scanner relies on (a single non-ASCII byte near an
/// `@import` could then panic the resolver).
fn strip_block_comments(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            out.push(b' ');
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    // Only ASCII comment delimiters were dropped; every other byte is copied
    // verbatim from a valid `&str`, so the result is still valid UTF-8.
    String::from_utf8(out).unwrap_or_else(|_| css.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn extracts_quoted_and_url_imports() {
        let css = r#"
            @import "tailwindcss";
            @import './tokens.css';
            @import url("theme.css");
            @import url(reset.css);
            @import "@scope/design-system";
            body { color: red; }
        "#;
        let specs = extract_import_specifiers(css);
        assert_eq!(
            specs,
            vec![
                "tailwindcss".to_string(),
                "./tokens.css".to_string(),
                "theme.css".to_string(),
                "reset.css".to_string(),
                "@scope/design-system".to_string(),
            ]
        );
    }

    #[test]
    fn non_ascii_css_does_not_panic_and_imports_still_extracted() {
        // A non-ASCII byte near an `@import` previously corrupted the byte
        // offsets (`byte as char`) and could panic the scanner mid-codepoint.
        let css = "/* コメント */\n@import \"./café.css\";\nbody::before{content:\"日本語\";}\n";
        let specs = extract_import_specifiers(css);
        assert_eq!(specs, vec!["./café.css".to_string()]);
    }

    #[test]
    fn skips_commented_out_imports() {
        let css = r#"
            /* @import "commented.css"; */
            @import "./real.css";
        "#;
        let specs = extract_import_specifiers(css);
        assert_eq!(specs, vec!["./real.css".to_string()]);
    }

    #[test]
    fn resolves_relative_imports_recursively_to_real_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("entry.css"),
            "@import \"tailwindcss\";\n@import './tokens.css';\n",
        )
        .unwrap();
        fs::write(root.join("tokens.css"), "@import './base.css';\n").unwrap();
        fs::write(root.join("base.css"), "body{}\n").unwrap();

        let resolved = resolve_css_imports(&root.join("entry.css"), root);
        let tokens_real = fs::canonicalize(root.join("tokens.css")).unwrap();
        let base_real = fs::canonicalize(root.join("base.css")).unwrap();
        assert!(resolved.contains(&tokens_real), "tokens.css resolved");
        assert!(
            resolved.contains(&base_real),
            "base.css resolved transitively"
        );
        // tailwindcss is virtual — never resolved, and the entry is excluded.
        assert_eq!(resolved.len(), 2);
    }

    #[test]
    fn resolves_workspace_package_through_symlink_to_real_path() {
        // Layout:
        //   proj/styles/styles.css  @import '@scope/design-system';
        //   real/design-system/{package.json(style: dist/tokens.css), dist/tokens.css}
        //   proj/node_modules/@scope/design-system -> ../../real/design-system (symlink)
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let proj = base.join("proj");
        let real_ds = base.join("real/design-system");
        fs::create_dir_all(proj.join("styles")).unwrap();
        fs::create_dir_all(proj.join("node_modules/@scope")).unwrap();
        fs::create_dir_all(real_ds.join("dist")).unwrap();
        fs::write(
            proj.join("styles/styles.css"),
            "@import \"tailwindcss\";\n@import '@scope/design-system';\n",
        )
        .unwrap();
        fs::write(
            real_ds.join("package.json"),
            r#"{"name":"@scope/design-system","style":"dist/tokens.css"}"#,
        )
        .unwrap();
        fs::write(real_ds.join("dist/tokens.css"), "body{}\n").unwrap();

        // Symlink the package into node_modules (the pnpm/workspace shape).
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_ds, proj.join("node_modules/@scope/design-system"))
            .unwrap();
        #[cfg(windows)]
        zfb_types::directory_link::create(
            &real_ds,
            &proj.join("node_modules/@scope/design-system"),
        )
        .unwrap();

        let resolved = resolve_css_imports(&proj.join("styles/styles.css"), &proj);
        let tokens_real = fs::canonicalize(real_ds.join("dist/tokens.css")).unwrap();
        assert_eq!(
            resolved,
            vec![tokens_real],
            "workspace dep resolves through the node_modules symlink to its real path"
        );
    }

    /// R10 (#5277): a BOM in the entry or an imported file stayed in front
    /// of its first selector, which made that rule dead.
    #[test]
    fn a_bom_in_the_entry_or_an_import_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let authored = "\u{feff}@import \"./a.css\";\n.entry { color: red; }\n";
        fs::write(&entry, authored).unwrap();
        fs::write(root.join("a.css"), "\u{feff}.first { color: blue; }\n").unwrap();
        let bundled = bundle_authored_css(&entry, root, authored).unwrap();
        assert!(!bundled.contains('\u{feff}'), "{bundled:?}");
        assert!(bundled.contains(".first"), "{bundled}");
        assert!(bundled.contains(".entry"), "{bundled}");
    }

    #[test]
    fn bundles_nested_local_imports_and_utf8_sources() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let authored = "@import \"./café.css\";\n.entry { content: \"日本語\"; }\n";
        fs::write(&entry, authored).unwrap();
        fs::write(
            root.join("café.css"),
            "@import \"./深い.css\";\n.café { color: red; }\n",
        )
        .unwrap();
        fs::write(root.join("深い.css"), ".nested { color: blue; }\n").unwrap();

        let bundled = bundle_authored_css(&entry, root, authored).unwrap();

        assert_eq!(bundled.matches(".nested").count(), 1);
        assert_eq!(bundled.matches(".café").count(), 1);
        assert!(bundled.contains("日本語"));
        assert!(!bundled.contains("café.css"));
        assert!(!bundled.contains("深い.css"));
    }

    #[test]
    fn bundles_cycle_without_duplicating_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let authored = "@import \"./a.css\";\n.entry { color: black; }\n";
        fs::write(&entry, authored).unwrap();
        fs::write(
            root.join("a.css"),
            "@import \"./entry.css\";\n.a { color: red; }\n",
        )
        .unwrap();

        let bundled = bundle_authored_css(&entry, root, authored).unwrap();

        assert_eq!(bundled.matches(".entry").count(), 1);
        assert_eq!(bundled.matches(".a {").count(), 1);
        assert!(!bundled.contains("@import \"./"));
    }

    #[test]
    fn unresolvable_local_import_reports_origin_and_specifier() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let authored = "@import \"./a.css\";\n";
        fs::write(&entry, authored).unwrap();
        fs::write(root.join("a.css"), "@import \"./missing.css\";\n").unwrap();

        let error = bundle_authored_css(&entry, root, authored)
            .unwrap_err()
            .to_string();

        assert!(error.contains("a.css"), "got: {error}");
        assert!(error.contains("./missing.css"), "got: {error}");
    }

    /// #5301: Lightning CSS closes blocks at end of input, so an unclosed
    /// `{` built silently. Both bundling entry points must stop with the
    /// file and line of the brace, in the entry and in an imported file.
    #[test]
    fn unclosed_block_in_entry_or_import_names_file_and_line() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let authored = ".ok { color: blue; }\n.a {\n  color: red;\n";
        fs::write(&entry, authored).unwrap();
        for error in [
            bundle_authored_css(&entry, root, authored).unwrap_err(),
            bundle_authored_css_with_assets(&entry, root, authored)
                .err()
                .unwrap(),
        ] {
            let located = error.downcast_ref::<CssSourceError>().expect("located");
            assert_eq!((located.line, located.column), (2, 4), "{error}");
            assert!(located.file.ends_with("entry.css"), "{error}");
        }

        let authored = "@import \"./a.css\";\n.ok { color: blue; }\n";
        fs::write(&entry, authored).unwrap();
        fs::write(
            root.join("a.css"),
            "\n\n@media print {\n  .b { color: red; }\n",
        )
        .unwrap();
        for error in [
            bundle_authored_css(&entry, root, authored).unwrap_err(),
            bundle_authored_css_with_assets(&entry, root, authored)
                .err()
                .unwrap(),
        ] {
            let located = error.downcast_ref::<CssSourceError>().expect("located");
            assert_eq!((located.line, located.column), (3, 14), "{error}");
            assert!(located.file.ends_with("a.css"), "{error}");
        }
    }

    /// #5301: a stylesheet of an installed package is closed silently as in
    /// 10.1.0, because its user cannot fix it; the user's own files still stop.
    #[test]
    fn unclosed_block_in_an_installed_package_still_builds() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let package = root.join("node_modules/.pnpm/open-pkg@1.0.0/node_modules/open-pkg");
        fs::create_dir_all(&package).unwrap();
        fs::write(package.join("package.json"), r#"{"style":"open.css"}"#).unwrap();
        fs::write(package.join("open.css"), ".pkg { color: purple;\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&package, root.join("node_modules/open-pkg")).unwrap();
        #[cfg(not(unix))]
        {
            let hoisted = root.join("node_modules/open-pkg");
            fs::create_dir_all(&hoisted).unwrap();
            fs::copy(package.join("package.json"), hoisted.join("package.json")).unwrap();
            fs::copy(package.join("open.css"), hoisted.join("open.css")).unwrap();
        }
        let authored = "@import \"open-pkg\";\n.ok { color: blue; }\n";
        fs::write(&entry, authored).unwrap();

        let bundled = bundle_authored_css(&entry, root, authored).unwrap();
        assert!(bundled.contains(".pkg"), "{bundled}");
        bundle_authored_css_with_assets(&entry, root, authored).unwrap();
    }

    #[test]
    fn bundles_package_import_through_existing_resolver() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let package = root.join("node_modules/@scope/design-system");
        fs::create_dir_all(package.join("dist")).unwrap();
        fs::write(
            package.join("package.json"),
            r#"{"style":"dist/tokens.css"}"#,
        )
        .unwrap();
        fs::write(
            package.join("dist/tokens.css"),
            ".package-token { color: purple; }\n",
        )
        .unwrap();
        let authored = "@import \"@scope/design-system\";\n";
        fs::write(&entry, authored).unwrap();

        let bundled = bundle_authored_css(&entry, root, authored).unwrap();

        assert_eq!(bundled.matches(".package-token").count(), 1);
        assert!(!bundled.contains("@scope/design-system"));
    }

    #[test]
    fn reports_only_canonical_manifests_used_by_css_exports() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let styles = root.join("styles");
        let installed_theme = root.join("node_modules/@fixture/theme");
        #[cfg(unix)]
        let theme = root.join("packages/theme");
        #[cfg(not(unix))]
        let theme = installed_theme.clone();
        fs::create_dir_all(&styles).unwrap();
        fs::create_dir_all(theme.join("dist")).unwrap();
        fs::create_dir_all(installed_theme.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&theme, &installed_theme).unwrap();
        fs::write(
            theme.join("package.json"),
            r#"{"name":"@fixture/theme","exports":{"./a.css":"./dist/a.css","./b.css":"./dist/b.css"}}"#,
        )
        .unwrap();
        fs::write(theme.join("dist/a.css"), ".a { color: red; }\n").unwrap();
        fs::write(theme.join("dist/b.css"), ".b { color: blue; }\n").unwrap();

        let other_package = root.join("node_modules/@fixture/other");
        fs::create_dir_all(other_package.join("dist")).unwrap();
        fs::write(
            other_package.join("package.json"),
            r#"{"name":"@fixture/other","exports":{"./theme.css":"./dist/theme.css"}}"#,
        )
        .unwrap();
        fs::write(
            other_package.join("dist/theme.css"),
            ".other { color: orange; }\n",
        )
        .unwrap();

        let legacy_package = root.join("node_modules/@fixture/legacy");
        fs::create_dir_all(&legacy_package).unwrap();
        fs::write(
            legacy_package.join("package.json"),
            r#"{"name":"@fixture/legacy"}"#,
        )
        .unwrap();
        fs::write(
            legacy_package.join("physical.css"),
            ".physical { color: green; }\n",
        )
        .unwrap();
        fs::write(styles.join("relative.css"), ".relative { color: black; }\n").unwrap();

        let exported_entry = styles.join("exported.css");
        let exported_css = concat!(
            "@import '@fixture/other/theme.css';\n",
            "@import '@fixture/theme/a.css';\n",
            "@import '@fixture/theme/b.css';\n",
        );
        fs::write(&exported_entry, exported_css).unwrap();
        let exported =
            bundle_authored_css_with_assets(&exported_entry, root, exported_css).unwrap();
        let manifest_dependencies: Vec<_> = exported
            .input_dependencies
            .iter()
            .filter(|dependency| dependency.kind == CssInputDependencyKind::PackageManifest)
            .map(|dependency| dependency.path.clone())
            .collect();
        let mut expected_manifests = vec![
            fs::canonicalize(installed_theme.join("package.json")).unwrap(),
            fs::canonicalize(other_package.join("package.json")).unwrap(),
        ];
        expected_manifests.sort();
        assert_eq!(manifest_dependencies, expected_manifests);

        let relative_entry = styles.join("relative-entry.css");
        let relative_css = "@import './relative.css';\n";
        fs::write(&relative_entry, relative_css).unwrap();
        let relative =
            bundle_authored_css_with_assets(&relative_entry, root, relative_css).unwrap();
        assert!(!relative
            .input_dependencies
            .iter()
            .any(|dependency| dependency.kind == CssInputDependencyKind::PackageManifest));

        let physical_entry = styles.join("physical-entry.css");
        let physical_css = "@import '@fixture/legacy/physical.css';\n";
        fs::write(&physical_entry, physical_css).unwrap();
        let physical =
            bundle_authored_css_with_assets(&physical_entry, root, physical_css).unwrap();
        assert!(!physical
            .input_dependencies
            .iter()
            .any(|dependency| dependency.kind == CssInputDependencyKind::PackageManifest));
    }

    #[test]
    fn preserves_external_forms_while_inlining_local_imports() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let authored = concat!(
            "@import \"https://example.com/web.css\";\n",
            "@import \"//example.com/protocol.css\";\n",
            "@import \"data:text/css,.data%7Bcolor:red%7D\";\n",
            "@import \"custom+v1.2:theme\";\n",
            "@import \"/root.css\";\n",
            "@import \"./local.css\";\n",
            ".entry { color: black; }\n",
        );
        fs::write(&entry, authored).unwrap();
        fs::write(root.join("local.css"), ".local { color: blue; }\n").unwrap();

        let bundled = bundle_authored_css(&entry, root, authored).unwrap();

        for external in [
            "https://example.com/web.css",
            "//example.com/protocol.css",
            "data:text/css,.data%7Bcolor:red%7D",
            "custom+v1.2:theme",
            "/root.css",
        ] {
            assert!(bundled.contains(external), "missing {external}:\n{bundled}");
        }
        assert_eq!(bundled.matches(".local").count(), 1);
        assert!(!bundled.contains("./local.css"));
    }

    #[test]
    fn preserves_media_supports_and_layer_import_conditions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let entry = root.join("entry.css");
        let authored = concat!(
            "@import \"./media.css\" screen and (min-width: 40rem);\n",
            "@import \"./supports.css\" supports(display: grid);\n",
            "@import \"./named.css\" layer(theme);\n",
            "@import \"./anonymous.css\" layer;\n",
        );
        fs::write(&entry, authored).unwrap();
        fs::write(root.join("media.css"), ".media-rule { color: red; }\n").unwrap();
        fs::write(
            root.join("supports.css"),
            ".supports-rule { display: grid; }\n",
        )
        .unwrap();
        fs::write(root.join("named.css"), ".named-rule { color: blue; }\n").unwrap();
        fs::write(
            root.join("anonymous.css"),
            ".anonymous-rule { color: green; }\n",
        )
        .unwrap();

        let bundled = bundle_authored_css(&entry, root, authored).unwrap();

        for rule in [
            ".media-rule",
            ".supports-rule",
            ".named-rule",
            ".anonymous-rule",
        ] {
            assert_eq!(bundled.matches(rule).count(), 1, "got:\n{bundled}");
        }
        assert!(
            bundled.contains("@media screen and (width >= 40rem)"),
            "got:\n{bundled}"
        );
        assert!(
            bundled.contains("@supports (display: grid)"),
            "got:\n{bundled}"
        );
        assert!(bundled.contains("@layer theme"), "got:\n{bundled}");
        assert!(bundled.contains("@layer {"), "got:\n{bundled}");
        assert!(!bundled.contains(".css\""));
    }
}
