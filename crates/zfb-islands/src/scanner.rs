//! `"use client"` AST scanner.
//!
//! Given page entry paths and a [`Resolver`], [`scan_islands`] walks the
//! reachable module graph and registers concrete SDK boundary children.
//!
//! ## Public-API contract
//!
//! - **Input**:
//!   - `pages: &[PathBuf]` — entry paths (typically absolute) the caller
//!     considers page roots. Whatever path representation the caller
//!     hands in is the same representation that comes back inside
//!     [`crate::Island::source_path`].
//!   - `resolver: &impl Resolver` — abstracts both module resolution and
//!     source reading. The default [`FsResolver`] hits the file system;
//!     tests use [`InMemoryResolver`].
//! - **Output**: an [`IslandsSet`] (`Vec<Island>`), sorted by
//!   `(source_path, component_name)`, with one entry per canonical target
//!   actually used as a reachable SDK `Island` child. Exporting or declaring
//!   a function in a client module does not register it by itself.
//! - **Independent graph facts**: directive-bearing client modules remain
//!   roots for `ScanMeta`, resource edges, package edges, workers, and staging
//!   even when they contribute no registration. A helper called by a target
//!   stays in the normal import closure; registry membership never prunes the
//!   module graph.
//!
//! ## "use client" detection
//!
//! A source file is a client-module graph root if its leading directive
//! prologue contains a string-literal expression statement whose value
//! equals `"use client"` — same rule Next.js uses. This marks client eligibility;
//! a function becomes a registry target only when a reachable SDK `Island`
//! boundary resolves to it. The rules:
//!
//! - The prologue is the run of expression-statement string literals at
//!   the top of the module. As soon as a non-string-literal-expr-stmt
//!   appears (a real statement, an import, anything else), the prologue
//!   ends.
//! - Both single and double quotes are tolerated; the AST stores the
//!   parsed value, not the source token, so quote style is invisible at
//!   this level.
//! - Other directives such as `"use strict"` may appear before, after, or
//!   alongside `"use client"` in the prologue. We accept `"use client"` if
//!   it appears anywhere in the prologue.
//! - Comments before the directive are ignored — SWC's parser leaves them
//!   out of the module body.
//!
//! ## Component identity
//!
//! The registration pass resolves SDK boundaries and their child bindings
//! through lexical bindings, imports, exports, and finite forwarding/fixed
//! wrapper summaries. Defining module and binding determine internal identity;
//! the selected export is an importable client route, and the actual function
//! name is the public marker. Aliases and re-exports preserve that marker.
//! The SDK specifier aliases `zfb` and `zfb/<subpath>` are normalized to
//! `@takazudo/zfb` and `@takazudo/zfb/<subpath>` before SDK classification or
//! demanded source resolution, so both spellings share the same definition.
//! A conflicting marker or a demanded dynamic/opaque target is an error with
//! its boundary location and a static rewrite hint.
//!
//! ## Cycles and dedup
//!
//! The graph walk and export resolution terminate on cycles. Target aliases
//! deduplicate by defining binding before marker collisions are checked.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use swc_core::atoms::Wtf8Atom;
use swc_core::common::sync::Lrc;
use swc_core::common::{FileName, Globals, Mark, SourceMap, SyntaxContext, GLOBALS};
use swc_core::ecma::ast::{
    BlockStmt, Callee, Decl, DefaultDecl, EsVersion, ExportSpecifier, Expr, ImportSpecifier, Lit,
    Module, ModuleDecl, ModuleExportName, ModuleItem, Pat, Program, Stmt,
};
use swc_core::ecma::parser::{lexer::Lexer, Parser, StringInput, Syntax, TsSyntax};
use swc_core::ecma::transforms::base::resolver as swc_resolver;
use thiserror::Error;
use zfb_build::swc_parse_error::describe_parse_error;
use zfb_plugin_resolver::{
    read_tsconfig_paths, resolve_raw_target_with_aliases, RawImportAliasContext, TsConfigPaths,
    TsPathAlias,
};
use zfb_types::{has_node_modules_segment, normalize_path_lexical};

use crate::bundler::Island;

mod registration;

/// Errors raised by [`scan_islands`].
#[derive(Debug, Error)]
pub enum ScanError {
    /// The resolver returned an error reading the given path.
    #[error("resolver failed for {path}: {message}")]
    Resolver {
        /// The path the scanner asked the resolver for.
        path: PathBuf,
        /// Stringified error message returned by the resolver.
        message: String,
    },
    /// SWC could not parse the source as TS/TSX.
    #[error("parse failed for {path}: {message}")]
    Parse {
        /// Path of the source that failed to parse.
        path: PathBuf,
        /// Diagnostic message from SWC.
        message: String,
    },
    /// A query-suffixed import used a form the Rust-side preprocessor cannot
    /// materialise safely.
    #[error("unsupported import query in {path}: {message}")]
    ImportQuery {
        /// Module containing the unsupported import.
        path: PathBuf,
        /// Helpful description including the supported `?raw` and `?url` forms.
        message: String,
    },
    /// A syntactically-supported terminal raw edge did not resolve to an
    /// exact on-disk/in-memory file.
    #[error("raw import resolution failed in {path} for {specifier:?}: {message}")]
    RawImport {
        /// Module containing the import.
        path: PathBuf,
        /// Query-free target specifier.
        specifier: String,
        /// Resolver/result detail.
        message: String,
    },
    /// A module worker matched the supported constructor shape but its entry
    /// could not be resolved as an exact first-party file.
    #[error("module-worker resolution failed in {path} for {specifier:?}: {message}")]
    ModuleWorker {
        /// Module containing the worker constructor.
        path: PathBuf,
        /// Literal first argument passed to `new URL(...)`.
        specifier: String,
        /// Resolution/validation detail.
        message: String,
    },
    /// `SharedWorker` is intentionally unsupported; leaving its authored URL
    /// untouched would produce a runtime 404 after bundling.
    #[error(
        "unsupported SharedWorker in {path} for {specifier:?}: zfb supports only `new Worker(new URL(\"./worker.ts\", import.meta.url), {{ type: \"module\" }})`"
    )]
    SharedWorker {
        /// Module containing the unsupported constructor.
        path: PathBuf,
        /// Literal first argument passed to `new URL(...)`.
        specifier: String,
    },
    /// An actual boundary target could not be resolved to a supported,
    /// unambiguous runtime function.
    #[error("unsupported island registration at {}:{line}:{column}: {message}", path.display())]
    Registration {
        /// Boundary use site.
        path: PathBuf,
        /// One-based source line.
        line: usize,
        /// One-based source column.
        column: usize,
        /// Binding trace, reason, and supported rewrite.
        message: String,
    },
}

/// Convenience alias for scanner results.
pub type ScanResult<T> = std::result::Result<T, ScanError>;

const RAW_RESOLUTION_MISS_MESSAGE: &str = "terminal target must be an existing exact project-local file (relative or configured tsconfig alias/baseUrl); no JS extension probing is applied";

/// The result of [`scan_islands`].
pub type IslandsSet = Vec<Island>;

/// A resolved terminal `?raw` edge.
///
/// Unlike an ordinary module edge, `target` is never pushed onto the scanner
/// DFS and is never parsed, even when its filename ends in `.js`. Consumers
/// mirror/watch the target and generate an ESM text wrapper separately.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RawImportEdge {
    /// Parsed JS/TS module containing the import declaration.
    pub importer: PathBuf,
    /// Exact resolved target whose text is requested.
    pub target: PathBuf,
}

/// One statically-discovered browser-only module-worker entry edge.
///
/// `source_path` is deliberately not part of the ordinary parent module
/// closure. The matched `new URL(...)` is rewritten to a flat emitted worker
/// companion, so SSR must never import or execute this browser-only entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModuleWorkerEdge {
    /// JS/TS module containing the matched `new Worker(...)` constructor.
    pub importer: PathBuf,
    /// Exact first-party worker entry resolved from the literal URL.
    pub source_path: PathBuf,
}

/// A resolved bare-specifier import edge that reached a first-party
/// workspace package through the pnpm `node_modules/<pkg>` symlink, rather
/// than a relative import or a tsconfig path alias (issue #1703, Stage
/// Escape Guards — Guard (a)).
///
/// Island-shadow and client-script staging symlink `node_modules` wholesale
/// while mirroring sibling rewrites (`?raw`, module workers, expanded globs)
/// at workspace-relative slots. A bare first-party package-name import
/// (`import { x } from "@scope/shared"`) resolves through that live
/// `node_modules` symlink straight to the UNPROCESSED source, silently
/// bypassing whatever staged rewrite the same closure needed. This edge is
/// the detection signal consumers hard-error on once staging is active for
/// the closure that recorded it — see
/// `materialise_islands_shadow_with_worker_context` and
/// `stage_client_script_preprocessing_with_worker_context` in
/// `crates/zfb/src/commands/build.rs`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorkspacePackageImportEdge {
    /// Parsed JS/TS module containing the bare package-name import.
    pub importer: PathBuf,
    /// The exact bare specifier as written in source (e.g. `@scope/shared`
    /// or `@scope/shared/subpath`).
    pub specifier: String,
    /// The resolved `node_modules/<pkg>` workspace-package root directory
    /// (before any subpath), canonicalised the same way
    /// [`Resolver::resolve`] canonicalises its own results.
    pub package_dir: PathBuf,
}

/// Metadata returned by [`scan_reachable_modules_with_meta`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReachableModulesMeta {
    /// Sorted, deduplicated ordinary module closure.
    pub modules: Vec<PathBuf>,
    /// Sorted, deduplicated raw terminal edges discovered in the ordinary
    /// closure and its browser-only first-party worker graphs.
    pub raw_import_edges: Vec<RawImportEdge>,
    /// Sorted, deduplicated module-worker edges found in the root closure and
    /// recursively in each first-party worker graph. Worker sources are not
    /// inserted into [`Self::modules`]. Installed `node_modules` graphs are a
    /// documented boundary and are skipped.
    pub module_worker_edges: Vec<ModuleWorkerEdge>,
    /// Sorted, deduplicated bare package-name import edges discovered in the
    /// ordinary closure and its browser-only first-party worker graphs that
    /// resolved through a workspace-package `node_modules` symlink (issue
    /// #1703, Guard (a)). See [`WorkspacePackageImportEdge`].
    pub workspace_package_edges: Vec<WorkspacePackageImportEdge>,
}

/// Side-channel metadata gathered during a scan that is not itself an
/// [`Island`].
///
/// Returned alongside the [`IslandsSet`] by [`scan_islands_with_meta`].
/// Kept separate from [`IslandsSet`] so the long-standing
/// `scan_islands -> Vec<Island>` contract (and every caller / test that
/// depends on it) is unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanMeta {
    /// True when some file reachable from a page opts the project into
    /// `<ClientRouter />` (issue #289). Detected from import / re-export
    /// declarations — see [`collect_client_router_facts`] and
    /// [`resolve_client_router_usage`]:
    ///
    /// - a named `ClientRouter` import from the `@takazudo/zfb-runtime`
    ///   barrel (covers both the `<ClientRouter />` JSX tag and the
    ///   function-call `{ClientRouter() as ...}` form), or
    /// - a direct import / re-export of the
    ///   `@takazudo/zfb-runtime/client-router` subpath, or
    /// - a named `ClientRouter` import / re-export from a *local* barrel
    ///   that transitively re-exports `@takazudo/zfb-runtime` through one
    ///   or more `export *` hops (issue #307).
    ///
    /// When set, the islands bundler injects a side-effect
    /// `import "@takazudo/zfb-runtime/client-router";` into the synthetic
    /// entry so the View Transitions runtime (`init()`) ships in
    /// `assets/islands.js` with no `"use client"` boilerplate on the
    /// consumer's side.
    ///
    /// For the barrel-import shapes above, this detection is the ONLY thing
    /// that activates the router: the `@takazudo/zfb-runtime` root barrel is
    /// side-effect-free (zfb#2437 — it re-exports `ClientRouter` from the pure
    /// component module, not the activation shim), so a missed detection means
    /// the component's `<meta>` tags render with no runtime behind them.
    ///
    /// Detection keys off the *import* of `ClientRouter`, not its actual
    /// JSX/call use: distinguishing an unused import would require
    /// whole-module identifier-usage analysis the scanner does not do.
    /// An unused `ClientRouter` import is a rare authoring mistake whose
    /// only cost is a few KB; treating the import as the signal keeps the
    /// scanner cheap.
    pub uses_client_router: bool,

    /// Count of reachable modules with a malformed `"use client"` directive
    /// (issue #822). A valid helper-only client module is not a near miss:
    /// its graph facts are retained without registering any target.
    ///
    /// This is a cheap "near-miss" heuristic, not a precise diagnostic.
    /// It flags the two authoring mistakes the empty-islands warning is
    /// actually written for:
    ///
    /// - a misplaced directive — `"use client"` appears, but not as the
    ///   first statement of the module prologue, so
    ///   [`has_use_client_directive`] rejects it; and
    /// - a misspelled / mis-cased directive (e.g. `"use  client"`,
    ///   `'use client '`) that still contains the `use client` substring.
    ///
    /// It deliberately does *not* try to detect islands that are simply
    /// unreachable from `pages/` (the scanner never reads those files, so
    /// it has nothing to inspect) — that case is left to documentation.
    ///
    /// The caller uses this to decide *how* to report an empty island
    /// set: when `> 0` there is a plausible authoring mistake, so the
    /// loud warning + verify-hint is justified; when `0` the project is
    /// island-free on purpose, so a quiet info note suffices and the
    /// verify-hint would be pure noise.
    pub near_miss_candidates: usize,

    /// Sorted, deduped paths of every module reachable from a `"use
    /// client"` island whose source contains an `import.meta.glob(...)`
    /// call expression (issue #1387, stopgap for #1385 pt.1).
    ///
    /// "Reachable from an island" means: the island's own source file
    /// (a module carrying a valid — see [`has_use_client_directive`] —
    /// `"use client"` directive), or any module transitively imported
    /// from it, following the exact same edges the DFS in
    /// [`scan_islands_with_meta`] already walks. This is computed by a
    /// second, smaller forward walk seeded from every discovered island
    /// module over the edge set gathered during the shared DFS — not a
    /// fresh page-rooted walk — so a module that uses `import.meta.glob`
    /// but is reachable ONLY from server-only pages/layouts (never from
    /// an island) is deliberately excluded: that usage is already
    /// supported by `zfb-build`'s SSR shadow materialisation and must not
    /// regress.
    ///
    /// Detection is presence-only — ANY call shape (eager, lazy/default,
    /// dynamic `import()` mode, …) is recorded, unlike zfb-build's
    /// `GlobCallCollector` which validates the call's arguments. The
    /// islands esbuild pipeline does not expand `import.meta.glob` in any
    /// form yet, so every shape ships the literal call to the browser and
    /// throws at hydration — presence alone is the signal this stopgap
    /// needs.
    ///
    /// Empty for the overwhelming common case (no `import.meta.glob`
    /// anywhere in the island graph) — nothing new for callers to react to
    /// in that common case.
    ///
    /// The caller (`build_default_islands_payload` / `rebundle_islands` in
    /// `crates/zfb/src/commands`) turns a non-empty list into a build-time
    /// error (or, in dev mode, a warning that skips the rebundle) naming
    /// the offending file(s) and linking
    /// <https://github.com/Takazudo/zudo-front-builder/issues/1385>. When
    /// the full islands-shadow fix lands, only the *condition* consuming
    /// this field needs to relax (e.g. narrow it to still-unsupported
    /// forms) — the detection here does not need to change.
    pub glob_reachable_from_islands: Vec<PathBuf>,

    /// Sorted, deduped resolved paths of EVERY module reachable from a
    /// `"use client"` island — the island's own file plus every module
    /// transitively imported from it, following the exact same edges the
    /// DFS walks (static `import`, `export … from`, `export *`, and
    /// string-literal dynamic `import()`; see
    /// [`collect_import_specifiers`]). This is the precise set the islands
    /// esbuild bundle will traverse starting from the island entries.
    ///
    /// Consumed by the #1404 islands-shadow materialisation
    /// (`build_default_islands_payload` in `crates/zfb/src/commands`): the
    /// shadow only has to concern itself with modules the island bundle
    /// actually reaches, and this set is the completeness contract for that
    /// — a module reachable from an island but MISSING here (a scanner
    /// edge the walk failed to follow) would become an unexpanded-glob hole
    /// or an unresolved import in the shadow, which is why the scanner's
    /// import-form coverage is pinned by parity unit tests.
    ///
    /// Superset of [`Self::glob_reachable_from_islands`] (the
    /// glob-containing subset). Empty when the project has no islands (or
    /// none is reachable from a page). Includes paths under `node_modules`
    /// for workspace-package islands — the shadow reaches those through a
    /// single `node_modules` symlink rather than materialising them
    /// individually, so the consumer filters this set to project-local
    /// paths before mirroring.
    pub island_reachable_modules: Vec<PathBuf>,

    /// Sorted, deduplicated terminal raw edges reachable from a `"use
    /// client"` island, including raw imports inside its browser-only worker
    /// graphs. Targets are intentionally absent from
    /// [`Self::island_reachable_modules`]: they are mirrored as assets but
    /// never traversed or parsed as executable source.
    pub raw_import_edges_from_islands: Vec<RawImportEdge>,

    /// Sorted module-worker edges reachable from an island, including nested
    /// workers reached through first-party worker imports. These browser-only
    /// entries remain separate from [`Self::island_reachable_modules`] so the
    /// SSR graph cannot accidentally execute them. Worker syntax inside real
    /// `node_modules` dependency trees is intentionally not traversed.
    pub module_worker_edges_from_islands: Vec<ModuleWorkerEdge>,

    /// Sorted, deduplicated bare package-name import edges reachable from a
    /// `"use client"` island, including inside its browser-only worker
    /// graphs, that resolved through a workspace-package `node_modules`
    /// symlink rather than a relative import or tsconfig path alias (issue
    /// #1703, Stage Escape Guards — Guard (a)). Scoped exactly like
    /// [`Self::raw_import_edges_from_islands`]: only edges reachable from an
    /// island root make it here, so a server-only-reachable workspace-package
    /// import is never recorded. Empty for the overwhelming common case (no
    /// package-name import of a first-party workspace sibling anywhere in
    /// the island graph).
    ///
    /// The caller (`materialise_islands_shadow_with_worker_context` /
    /// `stage_client_script_preprocessing_with_worker_context` in
    /// `crates/zfb/src/commands/build.rs`) hard-errors on a non-empty set —
    /// but only once shadow/preprocessing staging is already active for the
    /// closure, since staging is exactly the condition under which this
    /// edge silently bypasses the staged rewrite. See
    /// [`WorkspacePackageImportEdge`].
    pub workspace_package_edges_from_islands: Vec<WorkspacePackageImportEdge>,
}

/// Abstraction over module resolution + source reading.
///
/// The scanner doesn't know how a project lays out its files (real FS,
/// virtual FS, an in-memory test harness) — it asks the resolver. Edge
/// semantics are deliberately split across methods:
///
/// - [`Resolver::resolve`] turns a `(importer_dir, specifier)` pair into a
///   resolved path the scanner will use as both the visited-set key and
///   the [`Island::source_path`].
/// - [`Resolver::resolve_raw`] and [`Resolver::resolve_worker`] resolve exact
///   terminal/entry paths without ordinary JS extension probing.
/// - [`Resolver::read`] reads a previously-resolved path back as a string.
pub trait Resolver {
    /// Resolve a relative `specifier` (`./foo`, `../bar/baz`) against the
    /// importer's directory. Return `None` for bare specifiers (e.g.
    /// `vendor-lib`, `zfb`) or unresolvable paths — the scanner will
    /// then skip them.
    fn resolve(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf>;

    /// Resolve a binding required by an actual boundary even when the
    /// ordinary graph walk deliberately stops at a package traversal gate.
    fn resolve_demanded(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        self.resolve(importer_dir, specifier)
    }

    /// Resolve an exact query-free `?raw` target as a terminal asset edge.
    /// Implementations must not apply JS extension probing, TS source swaps,
    /// or `index.*` module resolution to this path.
    fn resolve_raw(&self, _importer_dir: &Path, _specifier: &str) -> Option<PathBuf> {
        None
    }

    /// Resolve an exact relative module-worker URL.
    ///
    /// Unlike [`Resolver::resolve`], this must not probe extensions, swap a
    /// `.js` spelling to TypeScript, resolve a directory index, or accept a
    /// bare/absolute/query-bearing specifier. `new URL(...)` names a concrete
    /// browser entry and the naming contract is derived from that exact file.
    fn resolve_worker(&self, _importer_dir: &Path, _specifier: &str) -> Option<PathBuf> {
        None
    }

    /// Report the workspace-package root directory when `specifier` is a
    /// bare specifier that [`Resolver::resolve`] would resolve through a
    /// pnpm-workspace `node_modules/<pkg>` symlink — as opposed to a
    /// relative import, a tsconfig path alias/baseUrl match, or a regular
    /// installed npm dependency (issue #1703, Stage Escape Guards —
    /// Guard (a)).
    ///
    /// Called by the scanner alongside [`Resolver::resolve`] for every
    /// resolved module edge; a `Some` return records a
    /// [`WorkspacePackageImportEdge`] the shadow-staging consumers in
    /// `crates/zfb/src/commands/build.rs` hard-error on once staging is
    /// active for the closure. The default implementation returns `None`,
    /// preserving existing `Resolver` semantics for implementations that
    /// don't distinguish workspace packages from other bare specifiers
    /// (e.g. [`InMemoryResolver`], unless configured via
    /// [`InMemoryResolver::with_workspace_package`]).
    fn workspace_package_root(&self, _importer_dir: &Path, _specifier: &str) -> Option<PathBuf> {
        None
    }

    /// Return the identity of the physical file `path` names.
    ///
    /// Two paths with the same identity are one module: a scan keeps the
    /// first spelling it meets (the caller's root spelling wins) and treats
    /// later aliases of the same file as already visited, so a project
    /// reached through a symlinked directory records each edge once
    /// (issue #4480). The identity is only compared, never reported. The
    /// default is the path itself, which keeps exact-path resolvers such as
    /// [`InMemoryResolver`] unchanged.
    fn file_identity(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    /// Read the source content for a previously-resolved path.
    ///
    /// The error type is `String` (rather than `std::io::Error` or a
    /// trait-specific type) so test resolvers and FS resolvers can both
    /// produce the same shape without lossy conversions.
    fn read(&self, path: &Path) -> std::result::Result<String, String>;
}

/// One reported spelling per [`Resolver::file_identity`] within one scan
/// (issue #4480). Seed it with the caller's roots first so their spelling is
/// the one every later alias maps back to.
#[derive(Debug, Default)]
struct ScanSpellings {
    by_identity: HashMap<PathBuf, PathBuf>,
    /// Memo of `spell` results, so each distinct spelling pays for one
    /// `file_identity` (a `realpath` for [`FsResolver`]) per scan.
    by_path: HashMap<PathBuf, PathBuf>,
}

impl ScanSpellings {
    fn spell<R: Resolver>(&mut self, resolver: &R, path: PathBuf) -> PathBuf {
        if let Some(spelled) = self.by_path.get(&path) {
            return spelled.clone();
        }
        let identity = resolver.file_identity(&path);
        let spelled = self
            .by_identity
            .entry(identity)
            .or_insert_with(|| path.clone())
            .clone();
        self.by_path.insert(path, spelled.clone());
        spelled
    }
}

/// Whether a specifier is bare (no `./`, `../`, or `/` prefix).
///
/// Bare specifiers use package resolution rather than relative file paths.
/// This predicate lets the scanner skip unresolved package imports unless its
/// workspace-package probe can map them to project source.
pub fn is_bare_specifier(specifier: &str) -> bool {
    !(specifier.starts_with("./") || specifier.starts_with("../") || specifier.starts_with('/'))
}

/// Filesystem-backed [`Resolver`].
///
/// Probes the same extensions as `zfb_render`'s loader: `.tsx`, `.ts`,
/// `.jsx`, `.js`, plus `index.<ext>` inside a directory.
///
/// In addition to relative-path resolution, this resolver understands
/// pnpm-workspace consumer layouts: when handed a bare specifier (e.g.
/// `@scope/pkg` or `pkg/sub`) it walks up from `importer_dir` looking
/// for `node_modules/<specifier>` and probes the symlinked package's
/// `package.json` (`source` → `module` → `main` → `index`) for a
/// scannable `.tsx` / `.ts` entry. This is what lets a pnpm-workspace
/// consumer's page module `import "@takazudo/zfb-blog-islands"` route
/// the scanner into the workspace package's source `.tsx` files so any
/// `"use client"` islands actually emit a production bundle.
///
/// The resolver also honours TypeScript path aliases declared in the
/// project's `tsconfig.json` (`compilerOptions.paths` +
/// `compilerOptions.baseUrl`). The nearest `tsconfig.json` is
/// auto-discovered by walking up from each importer's directory the
/// first time it's seen; the parsed alias table is cached on the
/// resolver so subsequent imports from the same project re-use it
/// without re-reading disk. Wildcard patterns of the form
/// `"@/*": ["src/*"]` are supported (the common case downstream
/// projects use); literal patterns also work. Conditional priorities
/// (`browser`, `node`, …) and the full Node.js `paths` spec are out of
/// scope for now — see issue #139 for the upstream tracker.
#[derive(Debug, Clone)]
pub struct FsResolver {
    /// File extensions probed for relative imports without an extension.
    pub probe_exts: Vec<String>,
    /// Whether bare specifiers are routed through the pnpm-workspace
    /// `node_modules/<specifier>` probe. Defaults to `true`; tests that
    /// want the legacy "skip every bare specifier" shape can flip it
    /// off via [`FsResolver::without_workspace_probe`].
    pub workspace_probe_enabled: bool,
    /// Canonical `node_modules/<pkg>` package roots of the injected-route
    /// entrypoints this scan was seeded with (issue #1268 Symptom 2).
    ///
    /// A preset can `injectRoute` a page whose realpath lives under
    /// `node_modules` (e.g. `@takazudo/zudo-doc/dist/routes/_chrome.js`).
    /// esbuild bundles that page as an app entry, so its own bare
    /// `import { Island } from "@takazudo/zfb"` — directly or through the
    /// package-chrome closure — must be descended into, the same single
    /// first hop the descent gate already grants a real page outside
    /// `node_modules`. Membership in one of these subtrees makes an
    /// importer *honorary project source*; see the descent policy in
    /// [`Resolver::resolve`]. Empty for an ordinary scan (no injected
    /// routes under `node_modules`).
    injected_route_roots: Vec<PathBuf>,
    /// Cache of `tsconfig_dir → parsed paths` for the nearest
    /// `tsconfig.json` discovered above each importer. Populated on
    /// first lookup; subsequent imports from the same project hit the
    /// in-memory entry instead of re-reading disk. `Arc<Mutex<…>>` so
    /// `Clone` is cheap and the cache is shared across clones (which
    /// the scanner makes when running in parallel test harnesses).
    tsconfig_cache: Arc<Mutex<HashMap<PathBuf, Option<TsConfigPaths>>>>,
    /// Optional project-root-scoped alias table for exact terminal
    /// `?raw` targets. Disabled by default so `FsResolver::new()`
    /// preserves the historical relative-only raw behavior until the
    /// production caller opts in with the project root.
    raw_alias_context: Option<FsRawAliasContext>,
    /// Plugin virtual modules (issue #3005): `specifier → synthetic path`.
    /// Consulted in the bare branch of [`Resolver::resolve`] after the
    /// tsconfig-alias check. Empty unless
    /// [`FsResolver::with_virtual_modules`] was called.
    virtual_modules: Arc<HashMap<String, PathBuf>>,
    /// `synthetic path → in-memory source`, served by [`Resolver::read`].
    /// Synthetic paths are never written to disk.
    virtual_sources: Arc<HashMap<PathBuf, String>>,
    /// Exact plugin alias bindings used by both SSR and browser bundlers.
    plugin_aliases: Arc<HashMap<String, PathBuf>>,
}

// TsConfigPaths and TsPathAlias are imported from zfb_plugin_resolver above.

#[derive(Debug, Clone)]
struct FsRawAliasContext {
    project_root: PathBuf,
    aliases: RawImportAliasContext,
}

impl Default for FsResolver {
    fn default() -> Self {
        Self {
            probe_exts: vec![
                ".tsx".to_string(),
                ".ts".to_string(),
                ".jsx".to_string(),
                ".js".to_string(),
            ],
            workspace_probe_enabled: true,
            injected_route_roots: Vec::new(),
            tsconfig_cache: Arc::new(Mutex::new(HashMap::new())),
            raw_alias_context: None,
            virtual_modules: Arc::new(HashMap::new()),
            virtual_sources: Arc::new(HashMap::new()),
            plugin_aliases: Arc::new(HashMap::new()),
        }
    }
}

impl FsResolver {
    /// Construct with the default extension probe order and
    /// pnpm-workspace probe enabled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct with the pnpm-workspace probe explicitly disabled —
    /// matches the pre-#122 behaviour where bare specifiers always
    /// resolved to `None`.
    pub fn without_workspace_probe() -> Self {
        Self {
            workspace_probe_enabled: false,
            ..Self::default()
        }
    }

    /// Seed the resolver with the injected-route entrypoints this scan
    /// uses (issue #1268 Symptom 2). Each entrypoint whose realpath lands
    /// under `node_modules` is reduced to its owning `node_modules/<pkg>`
    /// package root and recorded as honorary-project-source for the
    /// bare-specifier descent gate. Entrypoints outside `node_modules`
    /// (workspace-source routes) are ignored — the gate already lets their
    /// bare imports descend.
    pub fn with_injected_route_roots<I, P>(mut self, entrypoints: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.injected_route_roots = entrypoints
            .into_iter()
            .filter_map(|e| Self::injected_route_pkg_root(e.as_ref()))
            .collect();
        self
    }

    /// Enable exact `?raw` resolution through a caller-supplied
    /// tsconfig alias/baseUrl context scoped to `project_root`.
    ///
    /// Relative raw targets keep the historical path-preserving branch.
    /// Non-relative, non-absolute raw targets are delegated to
    /// `zfb_plugin_resolver`, which enforces exact-file resolution and
    /// project-root containment.
    pub fn with_raw_alias_context(
        mut self,
        project_root: impl AsRef<Path>,
        aliases: RawImportAliasContext,
    ) -> Self {
        self.raw_alias_context = Some(FsRawAliasContext {
            project_root: normalize_path_lexical(project_root.as_ref()),
            aliases,
        });
        self
    }

    /// Enable exact `?raw` alias/baseUrl resolution using
    /// `<project_root>/tsconfig.json`.
    pub fn with_project_root(self, project_root: impl AsRef<Path>) -> Self {
        let project_root = project_root.as_ref();
        let aliases = RawImportAliasContext::from_project_root(project_root);
        self.with_raw_alias_context(project_root, aliases)
    }

    /// Register plugin virtual modules (`ctx.addVirtualModule`) as
    /// `(specifier, source text)` pairs so the scan follows edges through
    /// them (issue #3005).
    ///
    /// Each specifier resolves to a synthetic
    /// `<project_root>/.zfb-virtual-scan-<encoded specifier>.tsx` path that
    /// is never written to disk; [`Resolver::read`] serves its source from
    /// memory. Its importer dir is therefore `project_root` — the same
    /// base esbuild resolves the materialised `.zfb-virtual-*.mjs` against.
    /// The prefix is deliberately NOT the plugin resolver's `.zfb-virtual-`
    /// temp class, which the in-project temp sweeper reaps.
    ///
    /// A tsconfig `paths` claim on the same specifier wins (user-wins, as
    /// `zfb_plugin_resolver::user_claims_specifier`).
    pub fn with_virtual_modules(
        mut self,
        project_root: impl AsRef<Path>,
        pairs: &[(String, String)],
    ) -> Self {
        let project_root = canonicalize_or_self(project_root.as_ref());
        let mut modules = HashMap::with_capacity(pairs.len());
        let mut sources = HashMap::with_capacity(pairs.len());
        for (specifier, source) in pairs {
            let path = virtual_scan_path(&project_root, specifier);
            modules.insert(specifier.clone(), path.clone());
            sources.insert(path, source.clone());
        }
        self.virtual_modules = Arc::new(modules);
        self.virtual_sources = Arc::new(sources);
        self
    }

    /// Add exact plugin aliases after user tsconfig paths and before virtual
    /// modules, matching the effective resolver's user-wins precedence.
    pub fn with_plugin_aliases(mut self, aliases: &[(String, String)]) -> Self {
        self.plugin_aliases = Arc::new(
            aliases
                .iter()
                .map(|(from, to)| (from.clone(), PathBuf::from(to)))
                .collect(),
        );
        self
    }

    /// Walk up from `start_dir` looking for the first ancestor that
    /// contains `node_modules/<specifier>` and return that path. The
    /// path is *not* canonicalised here — callers do that after
    /// probing for an actual entry file inside.
    fn locate_node_modules_pkg(start_dir: &Path, specifier: &str) -> Option<PathBuf> {
        let mut dir: Option<&Path> = Some(start_dir);
        while let Some(d) = dir {
            let candidate = d.join("node_modules").join(specifier);
            if candidate.exists() {
                return Some(candidate);
            }
            dir = d.parent();
        }
        None
    }

    /// True when `pkg_dir` (a `node_modules/<pkg>` entry) looks like a
    /// pnpm-workspace package — i.e. the entry is a symlink whose
    /// target lives OUTSIDE any `node_modules/` directory.
    ///
    /// pnpm's layout: workspace members are linked from
    /// `node_modules/<pkg>` directly to the source directory in the
    /// workspace tree (e.g. `packages/<pkg>/`). A regular installed
    /// dependency is linked from `node_modules/<pkg>` into the pnpm
    /// content-addressable store under `node_modules/.pnpm/<pkg>@<ver>/…`,
    /// so its canonical path still contains a `node_modules/` segment.
    ///
    /// This heuristic is intentionally conservative: it only descends
    /// into bare specifiers when there's clear evidence of a workspace
    /// package, so third-party imports like `vendor-lib/hooks` (real
    /// `node_modules/vendor-lib/dist/vendor-lib.js` after canonicalisation)
    /// stop at the resolver and never feed the scanner a transitive
    /// node_modules walk on every build. See codex-review on PR #125.
    fn is_workspace_package(pkg_dir: &Path) -> bool {
        // Symlink check: pnpm always places workspace members behind a
        // symlink at `node_modules/<pkg>`. A real `node_modules/<pkg>/`
        // directory (npm/yarn classic, or a flat layout) is NOT a
        // workspace package.
        let meta = match std::fs::symlink_metadata(pkg_dir) {
            Ok(m) => m,
            Err(_) => return false,
        };
        if !meta.file_type().is_symlink() {
            return false;
        }
        // Canonicalise the symlink target. If the canonical path
        // contains any `node_modules/` segment, it's the regular
        // dependency layout (`node_modules/.pnpm/<pkg>@<ver>/node_modules/<pkg>`)
        // — NOT a workspace package.
        let canon = match pkg_dir.canonicalize() {
            Ok(p) => p,
            Err(_) => return false,
        };
        !has_node_modules_segment(&canon)
    }

    /// True when `dir` has any `node_modules` path component — i.e. the
    /// importer is itself inside an installed package's tree.
    ///
    /// Used to scope the regular-npm-package descent (issue #999): a bare
    /// import made from inside a package's dist must NOT crawl into OTHER
    /// packages (no transitive package dependency-graph walk), so only project-source
    /// imports (importer outside `node_modules`) are allowed to enter a
    /// regular npm package. Mirrors the `node_modules`-segment heuristic
    /// [`Self::is_workspace_package`] already uses.
    fn is_inside_node_modules(dir: &Path) -> bool {
        has_node_modules_segment(dir)
    }

    /// Reduce an injected-route entrypoint path to the canonical
    /// `node_modules/<pkg>` (or `node_modules/@scope/pkg`) package root
    /// that owns it (issue #1268 Symptom 2).
    ///
    /// Canonicalised so the recorded root matches the symlink-resolved
    /// importer dirs the DFS produces (relative imports are canonicalised
    /// the moment they resolve). `None` when the entrypoint can't be
    /// canonicalised or resolves outside any `node_modules` segment —
    /// those routes are workspace/project source the descent gate already
    /// admits, so they need no honorary root.
    fn injected_route_pkg_root(entrypoint: &Path) -> Option<PathBuf> {
        let canon = entrypoint.canonicalize().ok()?;
        let comps: Vec<Component> = canon.components().collect();
        // The OWNING package is the one named by the LAST `node_modules`
        // segment — a route installed in the pnpm store canonicalises to
        // `…/node_modules/.pnpm/<pkg>@<ver>/node_modules/<pkg>/…`, and we
        // want the innermost `<pkg>`, not `.pnpm`.
        let nm_idx = comps.iter().rposition(|c| {
            matches!(c, Component::Normal(name) if *name == std::ffi::OsStr::new("node_modules"))
        })?;
        let name = match comps.get(nm_idx + 1) {
            Some(Component::Normal(n)) => n,
            _ => return None,
        };
        // A scoped package (`@scope/pkg`) spans two path segments.
        let take = if name.to_string_lossy().starts_with('@') {
            match comps.get(nm_idx + 2) {
                Some(Component::Normal(_)) => nm_idx + 3,
                _ => return None,
            }
        } else {
            nm_idx + 2
        };
        let mut root = PathBuf::new();
        for comp in &comps[..take] {
            root.push(comp.as_os_str());
        }
        Some(root)
    }

    /// Whether `importer_dir` lives inside an injected-route package's own
    /// subtree, making it honorary project source for bare-specifier
    /// descent (issue #1268 Symptom 2; see the gate in
    /// [`Resolver::resolve`]).
    ///
    /// Scoped to the route's OWN package subtree, so the exemption grants
    /// exactly one bare hop: the first hop lands inside a *different*
    /// `node_modules` package (the island's), which is not an
    /// injected-route root, so the hard invariant re-engages there.
    fn is_within_injected_route_closure(&self, importer_dir: &Path) -> bool {
        if self.injected_route_roots.is_empty() {
            return false;
        }
        // Canonicalise so a symlinked importer (the seed route's own dir,
        // pushed onto the DFS before any resolve canonicalises it) still
        // matches the canonical package roots. Fall back to the raw path
        // when canonicalisation fails (e.g. a synthetic test dir).
        let canon = importer_dir.canonicalize();
        let importer = canon.as_deref().unwrap_or(importer_dir);
        self.injected_route_roots.iter().any(|root| {
            let Ok(rel) = importer.strip_prefix(root) else {
                return false;
            };
            // Scoped to the route package's OWN subtree: a path that
            // re-enters a `node_modules` segment BELOW the root is a NESTED
            // dependency (npm/yarn install a package's deps under
            // `node_modules/<route-pkg>/node_modules/<dep>`), NOT the route's
            // own source. Treating it as honorary project source would let
            // the first allowed bare hop chain into that dependency's OWN
            // bare imports, defeating the single-hop stop and walking the
            // transitive framework-dependency graph the gate exists to block.
            !has_node_modules_segment(rel)
        })
    }

    /// Split a bare specifier into `(package, subpath)` where the
    /// package portion is the name pnpm resolves under `node_modules/`
    /// (`pkg` or `@scope/pkg`) and the subpath is the rest of the
    /// specifier (empty when none).
    fn split_bare_specifier(specifier: &str) -> (String, String) {
        if let Some(rest) = specifier.strip_prefix('@') {
            // Scoped: @scope/pkg[/sub]
            let mut parts = rest.splitn(3, '/');
            let scope = parts.next().unwrap_or("");
            let pkg = parts.next().unwrap_or("");
            let pkg_name = format!("@{scope}/{pkg}");
            let sub = parts.next().unwrap_or("");
            (pkg_name, sub.to_string())
        } else {
            // Plain: pkg[/sub]
            let mut parts = specifier.splitn(2, '/');
            let pkg = parts.next().unwrap_or("").to_string();
            let sub = parts.next().unwrap_or("").to_string();
            (pkg, sub)
        }
    }

    /// Probe an installed package directory for the specifier's actual
    /// source entry point.
    ///
    /// Subpath imports (`@scope/pkg/components/foo`) probe
    /// `<pkg_dir>/<subpath>` exactly first (with extensions appended,
    /// and finally as a directory containing `index.<ext>` — same shape
    /// the relative-path branch uses, so a workspace-package directory
    /// import behaves the same as a project-internal one). When that
    /// literal-subpath probe misses, fall back to `package.json`
    /// `exports["./<subpath>"]` for packages that redirect subpath
    /// imports into a different on-disk shape (e.g. `src/<sub>/index.ts`)
    /// — the common pattern for un-built TypeScript workspace packages.
    /// Conditional shapes (`{ "source": "...", "default": "..." }`) are
    /// flattened in priority `source` → `module` → `browser` → `default` →
    /// `import`; pattern
    /// entries (`*` wildcards) are intentionally not handled here.
    ///
    /// Bare-package imports (no subpath) read `package.json` and try
    /// `exports["."]` first, then `source` (the convention pnpm-workspace
    /// TypeScript packages use for un-built sources), then `module`, then
    /// `main`. If `package.json` is missing or doesn't point at a scannable
    /// file, fall back to probing `src/index.<ext>` and `index.<ext>` inside
    /// the package root — both common shapes for un-built workspace
    /// packages.
    ///
    /// **`exports` encapsulation gate** (`is_workspace = false`): Node treats
    /// a package declaring `exports` as encapsulated — `main`/`module`/
    /// top-level files are unreachable, and only the conditions listed in
    /// `exports` resolve. So when a REGULAR npm package has an `exports`
    /// field that yields no usable ESM target (e.g. a require-only CJS map),
    /// it is inert to this ESM-only scanner: the `source`/`module`/`main`
    /// and conventional `src/index`/`index` fallbacks are skipped, so a
    /// stray top-level `index.js` the `exports` gate forbids is never scanned
    /// (issue #999 require-only CJS hole). Workspace packages
    /// (`is_workspace = true`) keep the fallback — their un-built TS source
    /// commonly predates / omits an `exports` map.
    ///
    /// All resolved paths are clamped to live inside `pkg_dir` (after
    /// canonicalisation): a malicious `package.json` with
    /// `"source": "../../etc/passwd"` cannot punch out of the package
    /// directory.
    fn probe_package_entry(
        &self,
        pkg_dir: &Path,
        subpath: &str,
        is_workspace: bool,
    ) -> Option<PathBuf> {
        // Canonicalise once for clamp comparisons; if the package dir
        // can't be canonicalised (e.g. doesn't exist), fall back to the
        // raw path — the probe's `is_file()` checks will then fail
        // naturally on anything that doesn't actually live on disk.
        let pkg_root = pkg_dir
            .canonicalize()
            .unwrap_or_else(|_| pkg_dir.to_path_buf());

        let probe_dir_or_file = |candidate: PathBuf| -> Option<PathBuf> {
            self.probe_path_with_index(&candidate)
                .filter(|found| Self::is_inside(&pkg_root, found))
        };

        if !subpath.is_empty() {
            // 1) Literal-subpath probe — preserved as the fallback for
            //    the legacy package shape where on-disk layout matches
            //    the import shape (`<pkg_dir>/<subpath>`).
            let direct = pkg_dir.join(subpath);
            if let Some(found) = probe_dir_or_file(direct) {
                return Some(found);
            }

            // 2) `package.json` `exports["./<subpath>"]` — workspace
            //    TypeScript packages overwhelmingly redirect subpath
            //    imports into `src/<sub>/index.ts` via this map.
            let pkg_json_path = pkg_dir.join("package.json");
            if let Ok(text) = std::fs::read_to_string(&pkg_json_path) {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(target) = resolve_exports_subpath(&value, subpath) {
                        let candidate = pkg_dir.join(&target);
                        if let Some(found) = probe_dir_or_file(candidate) {
                            return Some(found);
                        }
                    }
                }
            }
            return None;
        }

        // 1) package.json hints — read once, try in priority order.
        let pkg_json_path = pkg_dir.join("package.json");
        if let Ok(text) = std::fs::read_to_string(&pkg_json_path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                // `exports["."]` first: modern packages (e.g. a published
                // `"type": "module"` dist with no `main`/`module`) expose
                // their entry only through the `exports` map, and Node
                // ignores `main` entirely once `exports` is present. This
                // is the shape `@takazudo/zudo-doc` ships (issue #999).
                if let Some(target) = resolve_exports_dot(&value) {
                    // The `exports` map names the entry, so a missing target
                    // (a linked package whose `dist/` is not built yet) is
                    // left to the bundler, which reports `Could not resolve`.
                    // Falling back to `src/index` scanned a file the bundler
                    // never reads (#5263).
                    return probe_dir_or_file(pkg_dir.join(&target));
                } else if !is_workspace && value.get("exports").is_some() {
                    // `exports` present on a REGULAR npm package but no usable
                    // ESM target: Node treats `exports` as an encapsulation
                    // boundary, so `main`/`module`/top-level files are
                    // unreachable. Bail out WITHOUT the conventional probe
                    // below, which would otherwise scan a stray top-level
                    // `index.js` the `exports` gate forbids (issue #999
                    // require-only CJS hole). Workspace packages fall through.
                    return None;
                }
                for field in ["source", "module", "main"] {
                    if let Some(rel) = value.get(field).and_then(|v| v.as_str()) {
                        let candidate = pkg_dir.join(rel);
                        if let Some(found) = probe_dir_or_file(candidate) {
                            return Some(found);
                        }
                    }
                }
            }
        }

        // 2) Conventional un-built workspace shapes.
        for prefix in ["src/index", "index"] {
            let candidate = pkg_dir.join(prefix);
            if let Some(found) = probe_dir_or_file(candidate) {
                return Some(found);
            }
        }
        None
    }

    /// Probe a candidate path the same way the relative-import branch
    /// of [`Resolver::resolve`] does: try the path as a file, then with
    /// each extension appended, and finally as a directory containing
    /// `index.<ext>`. Returns the first regular file that exists.
    fn probe_path_with_index(&self, candidate: &Path) -> Option<PathBuf> {
        if let Some(found) = Self::probe_with_extensions(candidate, &self.probe_exts) {
            return Some(found);
        }
        if candidate.is_dir() {
            for ext in &self.probe_exts {
                let probe = candidate.join(format!("index{ext}"));
                if probe.is_file() {
                    return Some(probe);
                }
            }
        }
        None
    }

    /// Try `path` as-is, then with TS-family swap candidates for any
    /// `.js`/`.jsx`/`.mjs`/`.cjs` specifier (the
    /// `moduleResolution: "Bundler"` / NodeNext convention where source
    /// is authored as `.ts`/`.tsx` but imports use the post-emit
    /// `.js`/`.jsx`/… extension), then with each `exts` entry appended.
    /// Returns the first hit that is a regular file.
    ///
    /// The TS-swap pass exists because TypeScript with
    /// `moduleResolution: "Bundler"` (or `"NodeNext"`) idiomatically has
    /// source files write `import "./foo.js"` even though the file on
    /// disk is `foo.tsx` — esbuild and tsc both transparently swap the
    /// extension when resolving. The islands scanner needs to do the
    /// same so it can follow imports through workspace TypeScript
    /// packages that ship un-built source. See issue #143 (the symptom
    /// was a downstream consumer with `*.tsx` workspace packages whose
    /// `import "./foo.js"` chain stopped at the first such specifier,
    /// missing every transitively-imported `"use client"` island).
    fn probe_with_extensions(path: &Path, exts: &[String]) -> Option<PathBuf> {
        // TS-family swap runs first so a stale `.js` artifact next to the
        // live `.tsx` doesn't shadow the source the bundler uses.
        for swapped in ts_swap_candidates(path) {
            if swapped.is_file() {
                return Some(swapped);
            }
        }
        if path.is_file() {
            return Some(path.to_path_buf());
        }
        for ext in exts {
            let mut probe = path.to_path_buf();
            let new_name = format!(
                "{}{}",
                probe.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                ext
            );
            probe.set_file_name(new_name);
            if probe.is_file() {
                return Some(probe);
            }
        }
        None
    }

    /// Whether `path`, after canonicalisation, lives at or below
    /// `root`. Used to clamp resolved package entries inside their
    /// `node_modules/<pkg>/` directory so a hostile `package.json`
    /// cannot redirect the scanner outside the package.
    fn is_inside(root: &Path, path: &Path) -> bool {
        let canon = match path.canonicalize() {
            Ok(p) => p,
            Err(_) => return false,
        };
        canon.starts_with(root)
    }

    /// Walk up from `start` looking for the nearest `tsconfig.json`.
    /// Returns the directory containing it, not the file path itself
    /// (callers join `tsconfig.json` themselves where needed). The
    /// shape mirrors [`Self::locate_node_modules_pkg`] — same
    /// "ancestor walk" pattern, no canonicalisation (callers handle
    /// that on the resolved file).
    fn locate_tsconfig_dir(start: &Path) -> Option<PathBuf> {
        let _probe = zfb_types::perf_probe::Scope::new(&zfb_types::perf_probe::ISL_TSCONFIG_LOCATE);
        let mut dir: Option<&Path> = Some(start);
        while let Some(d) = dir {
            if d.join("tsconfig.json").is_file() {
                return Some(d.to_path_buf());
            }
            dir = d.parent();
        }
        None
    }

    /// Try to resolve `specifier` against `tsconfig.json`
    /// `compilerOptions.paths`. Returns the first probe hit, or
    /// `None` when:
    ///
    /// - There is no `tsconfig.json` above `importer_dir`.
    /// - The tsconfig has no `compilerOptions.paths` entries.
    /// - No alias pattern matches the specifier.
    /// - A pattern matches but every substitution target's probe
    ///   (extension + index walk) misses.
    fn try_resolve_tsconfig_alias(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        let tsconfig_dir = Self::locate_tsconfig_dir(importer_dir)?;
        let entry = self.load_tsconfig_paths(&tsconfig_dir)?;
        // Collect every alias whose pattern matches the specifier,
        // then iterate in TypeScript's documented priority order:
        // most-specific (longest non-wildcard prefix) wins. With the
        // overlapping shape `{"@/*": [...], "@/components/*": [...]}`,
        // resolving `@/components/Button` must try `@/components/*`
        // first; only fall through to `@/*` when the more-specific
        // probe misses. Map order in the source `paths` object is
        // **not** stable across JSON parsers, so we cannot rely on
        // declaration order — we must rank by pattern shape.
        let mut matches: Vec<(&TsPathAlias, Option<String>, usize)> = entry
            .aliases
            .iter()
            .filter_map(|alias| {
                let captured = match_alias_pattern(&alias.pattern, specifier)?;
                Some((alias, captured, pattern_specificity(&alias.pattern)))
            })
            .collect();
        // Higher specificity score first. `sort_by_key` is stable,
        // so ties (e.g. two literal patterns of the same length)
        // keep declaration order and remain deterministic.
        matches.sort_by_key(|m| std::cmp::Reverse(m.2));
        for (alias, captured, _score) in matches {
            for target in &alias.targets {
                let substituted = substitute_alias_target(target, captured.as_deref());
                let candidate = entry.base_dir.join(&substituted);
                if let Some(found) = self.probe_path_with_index(&candidate) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Resolve an unmatched bare specifier against an explicit/inherited
    /// `compilerOptions.baseUrl`. This runs before `node_modules` lookup, as
    /// TypeScript and esbuild both prefer a project file at the baseUrl over a
    /// same-named installed package.
    fn try_resolve_tsconfig_base_url(
        &self,
        importer_dir: &Path,
        specifier: &str,
    ) -> Option<PathBuf> {
        let tsconfig_dir = Self::locate_tsconfig_dir(importer_dir)?;
        let entry = self.load_tsconfig_paths(&tsconfig_dir)?;
        let base_url = entry.base_url?;
        self.probe_path_with_index(&base_url.join(specifier))
    }

    /// Look up — and lazily populate — the parsed `paths` table for the
    /// `tsconfig.json` at `tsconfig_dir`. Cached on the resolver so a
    /// project's tsconfig is read at most once per resolver instance,
    /// and shared across `Clone`s.
    ///
    /// Delegates to [`zfb_plugin_resolver::read_tsconfig_paths`], which adds
    /// JSONC comment stripping (fixing a latent bug where a tsconfig with `//`
    /// comments silently broke alias resolution) and file-based `extends`
    /// resolution (supporting any tsconfig filename, e.g. `tsconfig.base.json`).
    fn load_tsconfig_paths(&self, tsconfig_dir: &Path) -> Option<TsConfigPaths> {
        let key = tsconfig_dir.to_path_buf();
        // Check cache first.
        {
            let cache = self.tsconfig_cache.lock().unwrap_or_else(|p| {
                tracing::warn!(
                    site = "FsResolver::tsconfig_cache",
                    "mutex poisoned, recovered"
                );
                p.into_inner()
            });
            if let Some(cached) = cache.get(&key) {
                return cached.clone();
            }
        }

        // Cache miss — parse from disk via the shared helper.
        let parsed = read_tsconfig_paths(&key);
        let mut cache = self.tsconfig_cache.lock().unwrap_or_else(|p| {
            tracing::warn!(
                site = "FsResolver::tsconfig_cache",
                "mutex poisoned, recovered"
            );
            p.into_inner()
        });
        cache.insert(key, parsed.clone());
        parsed
    }
}

/// Score `pattern`'s specificity for the
/// most-specific-pattern-wins rule TypeScript applies when more than
/// one `compilerOptions.paths` key matches the specifier.
///
/// The score is the length of the longest non-wildcard run in the
/// pattern. Literal patterns (no `*`) score their full length, so
/// they always beat any wildcard form of the same prefix; wildcards
/// score the longer of the prefix-before-`*` and suffix-after-`*`
/// runs. Two patterns with identical scores keep their declaration
/// order (the caller uses a stable sort).
///
/// This deliberately mirrors the TypeScript Compiler's own
/// `getBestPathPattern` shape: the longest fixed prefix is the
/// dominant tiebreaker; an exact match wins by sheer length.
fn pattern_specificity(pattern: &str) -> usize {
    if let Some(star_idx) = pattern.find('*') {
        let prefix_len = star_idx;
        let suffix_len = pattern.len().saturating_sub(star_idx + 1);
        prefix_len.max(suffix_len)
    } else {
        pattern.len()
    }
}

/// Match `specifier` against an alias `pattern` from
/// `compilerOptions.paths`.
///
/// Returns:
///
/// - `Some(None)` — pattern is a literal (no `*`) and matches the
///   specifier exactly.
/// - `Some(Some(rest))` — pattern is a wildcard (`prefix*` / `prefix*suffix`)
///   and matches; `rest` is the substring that fills the `*`.
/// - `None` — no match.
///
/// At most one `*` is honoured (the TypeScript spec). Patterns with
/// multiple `*`s are skipped (`None`) rather than treated as literals
/// — silently matching nothing is safer than half-supporting the
/// shape.
fn match_alias_pattern(pattern: &str, specifier: &str) -> Option<Option<String>> {
    let star_count = pattern.matches('*').count();
    match star_count {
        0 => {
            if pattern == specifier {
                Some(None)
            } else {
                None
            }
        }
        1 => {
            let star_idx = pattern.find('*')?;
            let prefix = &pattern[..star_idx];
            let suffix = &pattern[star_idx + 1..];
            if specifier.starts_with(prefix) && specifier.ends_with(suffix) {
                let captured =
                    &specifier[prefix.len()..specifier.len().saturating_sub(suffix.len())];
                Some(Some(captured.to_string()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Substitute the captured wildcard fragment back into a
/// `compilerOptions.paths` target.
///
/// `target` mirrors the alias-pattern shape: zero `*` means the target
/// is a literal substitution (used as-is); one `*` means we splice
/// `rest` (the captured fragment from [`match_alias_pattern`]) into
/// the wildcard slot. Unbalanced shapes (literal pattern paired with
/// wildcard target, or vice versa) are tolerated by treating the
/// missing `rest` as the empty string.
fn substitute_alias_target(target: &str, rest: Option<&str>) -> String {
    let captured = rest.unwrap_or("");
    if let Some(star_idx) = target.find('*') {
        let mut out = String::with_capacity(target.len() + captured.len().saturating_sub(1));
        out.push_str(&target[..star_idx]);
        out.push_str(captured);
        out.push_str(&target[star_idx + 1..]);
        out
    } else {
        target.to_string()
    }
}

/// Look up `exports["./<subpath>"]` in a parsed `package.json` and
/// return the redirected on-disk relative path, if any.
///
/// Supports the two shapes workspace TypeScript packages use:
///
/// - Single string: `"./sub": "./src/sub/index.ts"` — returned as-is.
/// - Conditional object: `"./sub": { "source": "...", "default": "..." }`
///   — flattened in priority `source` → `module` → `browser` → `default` →
///   `import` to prefer un-built source, then browser-compatible output.
///
/// **Out of scope** (intentional limits):
///
/// - Subpath patterns with `*` wildcards (`"./components/*": "..."`).
///   The downstream consumers that motivated this fix all use literal
///   keys; pattern support is left for a follow-up if needed.
/// - Full Node.js conditional priority (`browser`, `node`, etc.). The
///   `source` / `default` / `import` walk is intentionally minimal —
///   workspace packages overwhelmingly use one of those three.
/// - Top-level `exports` shorthand (a bare string or array at the root
///   of `exports`, with no `./<sub>` keys). That shape is the
///   "no-subpath" case which the bare-package branch already handles
///   via `module` / `main`.
fn resolve_exports_subpath(pkg_json: &serde_json::Value, subpath: &str) -> Option<String> {
    let exports = pkg_json.get("exports")?;
    let key = format!("./{subpath}");
    let entry = exports.get(&key)?;
    flatten_exports_entry(entry)
}

/// Resolve the top-level package entry (`import "@scope/pkg"`, no subpath)
/// from a parsed `package.json` `exports` field. Returns the redirected
/// on-disk relative path, if any.
///
/// Handles the three `exports` shapes a top-level entry can take:
///
/// - **Shorthand string / array** — `"exports": "./index.js"` or
///   `["./a.js", "./b.js"]` — flattened directly (first usable string).
/// - **Subpath map** — `{ ".": <entry>, "./sub": … }` — the `"."` entry is
///   flattened. A subpath map with no explicit `"."` key has no top-level
///   entry, so `None` is returned (the caller falls back to
///   `module`/`main`).
/// - **Dot-condition object** — `{ "import": "…", "default": "…" }` with no
///   `"./"`-prefixed keys — the whole object IS the dot export's condition
///   set, flattened in the usual `source → default → import` priority.
///
/// Conditional flattening (and the `module`/`require`/`types` conditions it
/// intentionally skips) is shared with [`flatten_exports_entry`]; see its
/// docs. This is the `"."` analogue of [`resolve_exports_subpath`], added
/// for issue #999 (npm dist packages that expose their entry only through
/// `exports`, with no `main`/`module`).
fn resolve_exports_dot(pkg_json: &serde_json::Value) -> Option<String> {
    let exports = pkg_json.get("exports")?;
    match exports {
        serde_json::Value::String(_) | serde_json::Value::Array(_) => {
            flatten_exports_entry(exports)
        }
        serde_json::Value::Object(map) => {
            if let Some(dot) = map.get(".") {
                flatten_exports_entry(dot)
            } else if map.keys().any(|k| k.starts_with("./")) {
                // A subpath map without an explicit "." entry: no
                // top-level export. Fall back to `module`/`main`.
                None
            } else {
                // No "./"-prefixed keys: the object is the dot export's
                // condition set (e.g. `{ "import": …, "default": … }`).
                flatten_exports_entry(exports)
            }
        }
        _ => None,
    }
}

/// Recursively pick a target string out of an `exports` entry value.
///
/// Plain strings are returned verbatim; conditional objects are
/// walked in priority `source` → `module` → `browser` → `default` → `import`.
/// The first key
/// that resolves to a string (after recursion through nested
/// conditional shapes) wins. Arrays of fallbacks (`["./a", "./b"]`)
/// take the first string entry.
fn flatten_exports_entry(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Object(_) => {
            // Priority: `source` (un-built TS workspace source) → `module`
            // (generic ESM dist) → `browser` (browser-compatible dist) →
            // `default` → `import` (generic ESM entry conditions).
            // `require`/`types`/`node` are intentionally skipped — we only
            // scan ESM source. `default` is kept ahead of `import` to
            // preserve the pre-#999 contract (see the
            // `resolve_exports_subpath_prefers_*` tests).
            // NOTE: Node resolves `exports` conditions in the order the
            // package author writes them; this scanner deliberately imposes a
            // fixed ESM-only priority instead — pinning `module` ahead of
            // `default` — diverging from Node's author-controlled
            // condition-order semantics.
            for cond in ["source", "module", "browser", "default", "import"] {
                if let Some(inner) = value.get(cond) {
                    if let Some(found) = flatten_exports_entry(inner) {
                        return Some(found);
                    }
                }
            }
            None
        }
        serde_json::Value::Array(arr) => {
            for inner in arr {
                if let Some(found) = flatten_exports_entry(inner) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Generate TS-family swap candidate paths for a candidate that uses
/// a JS-family extension (`.js`, `.jsx`, `.mjs`, `.cjs`).
///
/// `moduleResolution: "Bundler"` and `"NodeNext"` accept import
/// specifiers that name the post-emit JS file (`./foo.js`) even when
/// the on-disk source is `./foo.tsx`. esbuild and `tsc` both swap the
/// extension transparently; the islands scanner needs the same logic
/// so it can follow imports through workspace TypeScript packages
/// that ship un-built source.
///
/// Mapping (matches TypeScript's `getSuffixedSubstitutions` ordering):
///
/// - `.js`  → `.ts`,  `.tsx`
/// - `.jsx` → `.tsx`
/// - `.mjs` → `.mts`
/// - `.cjs` → `.cts`
///
/// Returns an empty vector for any other extension (or no extension)
/// so callers fall straight through to the legacy "append extension"
/// probe loop. Match is ASCII-case-insensitive for filesystems that
/// case-fold (macOS default, Windows).
fn ts_swap_candidates(path: &Path) -> Vec<PathBuf> {
    let Some(ext_os) = path.extension() else {
        return Vec::new();
    };
    let Some(ext) = ext_os.to_str() else {
        return Vec::new();
    };
    let lower = ext.to_ascii_lowercase();
    let swaps: &[&str] = match lower.as_str() {
        "js" => &["ts", "tsx"],
        "jsx" => &["tsx"],
        "mjs" => &["mts"],
        "cjs" => &["cts"],
        _ => return Vec::new(),
    };
    swaps
        .iter()
        .map(|new_ext| path.with_extension(new_ext))
        .collect()
}

impl Resolver for FsResolver {
    fn resolve(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        // Helper: turn a found path into the canonical (symlink-resolved,
        // `..`-collapsed) form so the visited set and Island::source_path
        // are stable regardless of how many times the same file is reached
        // through different specifiers.
        let _probe = zfb_types::perf_probe::Scope::new(&zfb_types::perf_probe::ISL_RESOLVE);
        let canonicalize = |p: PathBuf| {
            let _probe = zfb_types::perf_probe::Scope::new(&zfb_types::perf_probe::ISL_CANON);
            p.canonicalize().unwrap_or(p)
        };

        if is_bare_specifier(specifier) {
            // 1) tsconfig path aliases (issue #139). Bare specifiers
            //    like `@/components/foo` are not on the
            //    relative-import path, so they would otherwise fall
            //    through to the node_modules / workspace probe. Walk
            //    up from the importer to find the nearest
            //    `tsconfig.json`, parse `compilerOptions.paths`, and
            //    if the specifier matches an alias, probe the
            //    substitution targets like a relative path.
            if let Some(found) = self.try_resolve_tsconfig_alias(importer_dir, specifier) {
                return Some(canonicalize(found));
            }
            if let Some(target) = self.plugin_aliases.get(specifier) {
                if target.is_file() {
                    return Some(canonicalize(target.clone()));
                }
                for candidate in ts_swap_candidates(target) {
                    if candidate.is_file() {
                        return Some(canonicalize(candidate));
                    }
                }
                for ext in &self.probe_exts {
                    let candidate = target.with_file_name(format!(
                        "{}{}",
                        target.file_name()?.to_string_lossy(),
                        ext
                    ));
                    if candidate.is_file() {
                        return Some(canonicalize(candidate));
                    }
                }
                if target.is_dir() {
                    for ext in &self.probe_exts {
                        let index = target.join(format!("index{ext}"));
                        if index.is_file() {
                            return Some(canonicalize(index));
                        }
                    }
                }
            }
            // 2) Plugin virtual modules (issue #3005) — after the user's
            //    alias claim, before baseUrl / node_modules probing. The
            //    synthetic path does not exist, so it is not canonicalised.
            if let Some(synthetic) = self.virtual_modules.get(specifier) {
                return Some(synthetic.clone());
            }
            if let Some(found) = self.try_resolve_tsconfig_base_url(importer_dir, specifier) {
                return Some(canonicalize(found));
            }

            if !self.workspace_probe_enabled {
                return None;
            }
            // Ignore obviously-not-on-disk specifiers that surface in
            // every project (the framework-provided ones zfb_render's
            // loader fakes). Walking node_modules for these is wasted
            // work; failing the probe also means we skip them silently.
            let (pkg_name, subpath) = Self::split_bare_specifier(specifier);
            let pkg_dir = Self::locate_node_modules_pkg(importer_dir, &pkg_name)?;
            // Descent policy for bare specifiers:
            //
            // - **pnpm-workspace packages** (a symlink at
            //   `node_modules/<pkg>` whose canonical target lives OUTSIDE
            //   `node_modules/`) are always entered — un-built TS source
            //   carries `"use client"` islands.
            // - **Regular npm packages** (the symlink resolves into
            //   `node_modules/.pnpm/…`, or a plain installed dir) are entered
            //   ONLY when the importer is NOT itself inside `node_modules` —
            //   i.e. a page/component in project (or workspace-package)
            //   source reaching a dist-shipped `"use client"` module
            //   directly, or through the package's own relative-import
            //   barrels.
            //
            // Hard invariant: a bare import made from INSIDE `node_modules`
            // — one package's dist reaching for a dependency,
            // `@takazudo/zfb-runtime`, another `@scope/pkg`, … — is NEVER
            // followed. The scan never walks a package's transitive
            // dependency graph; once inside a regular package only its own
            // RELATIVE-import closure is traversed.
            //
            // Exemption (issue #1268 Symptom 2): an injected-route
            // entrypoint whose realpath is under `node_modules` (a preset's
            // `injectRoute` page + its package-chrome closure) is honorary
            // project source. esbuild bundles it as an app entry, so its own
            // `import { Island } from "@takazudo/zfb"` — directly or through
            // the chrome closure — must reach that island's `"use client"`
            // module, the SAME single first hop the gate already grants a
            // real page outside `node_modules`. The exemption is scoped to
            // the route's OWN package subtree, so it grants exactly that one
            // hop: once it lands inside the island package (a different
            // `node_modules` subtree, NOT an injected-route root) the
            // invariant re-engages and the island package's transitive bare
            // deps still stop here.
            let is_workspace = Self::is_workspace_package(&pkg_dir);
            if !is_workspace
                && Self::is_inside_node_modules(importer_dir)
                && !self.is_within_injected_route_closure(importer_dir)
            {
                return None;
            }
            return self
                .probe_package_entry(&pkg_dir, &subpath, is_workspace)
                .map(canonicalize);
        }

        let candidate = importer_dir.join(specifier);

        // 1) TS-family swap (`.js` → `.ts`/`.tsx`, `.jsx` → `.tsx`,
        //    `.mjs` → `.mts`, `.cjs` → `.cts`) — the
        //    `moduleResolution: "Bundler"` / NodeNext convention where
        //    sources author `import "./foo.js"` against an on-disk
        //    `foo.tsx`. The TS sibling wins over a same-named `.js` so a
        //    stale build artifact next to live source can't shadow the
        //    real source the bundler will use. See
        //    [`Self::probe_with_extensions`] for the motivation and
        //    issue reference.
        for swapped in ts_swap_candidates(&candidate) {
            if swapped.is_file() {
                return Some(canonicalize(swapped));
            }
        }

        // 2) Exact match.
        if candidate.is_file() {
            return Some(canonicalize(candidate));
        }

        // 3) Probe extensions.
        for ext in &self.probe_exts {
            let mut probe = candidate.clone();
            let new_name = format!(
                "{}{}",
                probe.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                ext
            );
            probe.set_file_name(new_name);
            if probe.is_file() {
                return Some(canonicalize(probe));
            }
        }

        // 4) `index.<ext>` inside a directory.
        if candidate.is_dir() {
            for ext in &self.probe_exts {
                let probe = candidate.join(format!("index{ext}"));
                if probe.is_file() {
                    return Some(canonicalize(probe));
                }
            }
        }

        None
    }

    fn resolve_demanded(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        if let Some(path) = self.resolve(importer_dir, specifier) {
            return Some(path);
        }
        if !is_bare_specifier(specifier) || !self.workspace_probe_enabled {
            return None;
        }
        let (package, subpath) = Self::split_bare_specifier(specifier);
        let package_dir = Self::locate_node_modules_pkg(importer_dir, &package)?;
        let workspace = Self::is_workspace_package(&package_dir);
        self.probe_package_entry(&package_dir, &subpath, workspace)
            .map(|path| canonicalize_or_self(&path))
    }

    fn resolve_raw(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        if !(specifier.starts_with("./") || specifier.starts_with("../")) {
            if Path::new(specifier).is_absolute() {
                return None;
            }
            let context = self.raw_alias_context.as_ref()?;
            return resolve_raw_target_with_aliases(
                importer_dir,
                specifier,
                &context.project_root,
                &context.aliases,
            )
            .ok();
        }
        let candidate = normalize_path_lexical(&importer_dir.join(specifier));
        if !candidate.is_file() {
            return None;
        }
        // Preserve the logical spelling (including a project-local symlink
        // alias). Dev invalidation registers both this alias and its current
        // canonical target so retarget/delete events remain observable.
        Some(candidate)
    }

    fn resolve_worker(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        if !(specifier.starts_with("./") || specifier.starts_with("../"))
            || specifier.contains(['?', '#'])
        {
            return None;
        }
        let candidate = normalize_path_lexical(&importer_dir.join(specifier));
        candidate.is_file().then_some(candidate)
    }

    fn workspace_package_root(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        if !is_bare_specifier(specifier) {
            return None;
        }
        // A tsconfig path alias or baseUrl match takes priority in
        // `resolve()` above and never touches `node_modules` — mirror that
        // precedence so an aliased bare specifier is never misreported as a
        // workspace-package edge.
        if self
            .try_resolve_tsconfig_alias(importer_dir, specifier)
            .is_some()
            || self
                .try_resolve_tsconfig_base_url(importer_dir, specifier)
                .is_some()
        {
            return None;
        }
        if self.virtual_modules.contains_key(specifier) {
            return None;
        }
        if !self.workspace_probe_enabled {
            return None;
        }
        let (pkg_name, _subpath) = Self::split_bare_specifier(specifier);
        let pkg_dir = Self::locate_node_modules_pkg(importer_dir, &pkg_name)?;
        if !Self::is_workspace_package(&pkg_dir) {
            return None;
        }
        pkg_dir.canonicalize().ok()
    }

    fn file_identity(&self, path: &Path) -> PathBuf {
        if is_virtual_scan_path(path) {
            return path.to_path_buf();
        }
        canonicalize_or_self(path)
    }

    fn read(&self, path: &Path) -> std::result::Result<String, String> {
        if let Some(source) = self.virtual_sources.get(path) {
            return Ok(source.clone());
        }
        let _probe = zfb_types::perf_probe::Scope::new(&zfb_types::perf_probe::ISL_READ);
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }
}

/// In-memory [`Resolver`] for tests and integration harnesses.
///
/// Resolution probes the same extension list as [`FsResolver`], but
/// against the in-memory `files` map instead of the file system.
///
/// Note on path normalization: where [`FsResolver`] uses
/// `std::fs::canonicalize` (which also resolves symlinks), this resolver
/// only collapses `.` / `..` lexically via [`normalize_path_lexical`].
/// That's enough for the tests' synthetic paths but is intentionally
/// less powerful than the real-FS path; production code should always
/// use [`FsResolver`].
#[derive(Debug, Clone, Default)]
pub struct InMemoryResolver {
    /// Map of resolved-path → source text.
    pub files: HashMap<PathBuf, String>,
    /// Probe extensions; mirrors [`FsResolver::probe_exts`].
    pub probe_exts: Vec<String>,
    /// Bare specifiers that simulate resolving through a pnpm-workspace
    /// `node_modules` symlink (issue #1703, Guard (a)): maps the exact
    /// specifier to `(resolved entry file, workspace-package root dir)`.
    /// `resolve()` returns the entry file; `workspace_package_root()`
    /// reports the root dir. Lets tests exercise
    /// [`Resolver::workspace_package_root`] without touching the real
    /// filesystem, unlike [`FsResolver`] (which derives this from an actual
    /// `node_modules/<pkg>` symlink). A bare specifier absent from this map
    /// still resolves to `None`, preserving the historical "no
    /// node_modules probing" in-memory behavior.
    pub workspace_packages: HashMap<String, (PathBuf, PathBuf)>,
}

impl InMemoryResolver {
    /// Construct a fresh resolver with the standard probe extensions.
    pub fn new() -> Self {
        Self {
            files: HashMap::new(),
            probe_exts: vec![
                ".tsx".to_string(),
                ".ts".to_string(),
                ".jsx".to_string(),
                ".js".to_string(),
            ],
            workspace_packages: HashMap::new(),
        }
    }

    /// Insert a source file into the map (chainable).
    pub fn with_file(mut self, path: impl Into<PathBuf>, source: impl Into<String>) -> Self {
        self.files.insert(path.into(), source.into());
        self
    }

    /// Insert a source file (mutating).
    pub fn insert(&mut self, path: impl Into<PathBuf>, source: impl Into<String>) {
        self.files.insert(path.into(), source.into());
    }

    /// Register a bare specifier as resolving through a simulated
    /// pnpm-workspace `node_modules` symlink (chainable). `entry` is what
    /// `resolve()` returns; `package_dir` is the workspace-package root
    /// [`Resolver::workspace_package_root`] reports.
    pub fn with_workspace_package(
        mut self,
        specifier: impl Into<String>,
        entry: impl Into<PathBuf>,
        package_dir: impl Into<PathBuf>,
    ) -> Self {
        self.workspace_packages
            .insert(specifier.into(), (entry.into(), package_dir.into()));
        self
    }
}

impl Resolver for InMemoryResolver {
    fn resolve(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        if is_bare_specifier(specifier) {
            return self
                .workspace_packages
                .get(specifier)
                .map(|(entry, _package_dir)| entry.clone());
        }
        // Lexically normalise the candidate so `pages/../components/x`
        // matches the same key the test wrote with `components/x`.
        let candidate = normalize_path_lexical(&importer_dir.join(specifier));

        // TS-family swap runs first so a stale `.js` doesn't shadow the
        // live `.tsx`. See [`ts_swap_candidates`] for rationale.
        for swapped in ts_swap_candidates(&candidate) {
            if self.files.contains_key(&swapped) {
                return Some(swapped);
            }
        }

        if self.files.contains_key(&candidate) {
            return Some(candidate);
        }

        for ext in &self.probe_exts {
            let mut probe = candidate.clone();
            let new_name = format!(
                "{}{}",
                probe.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                ext
            );
            probe.set_file_name(new_name);
            if self.files.contains_key(&probe) {
                return Some(probe);
            }
        }

        // `index.<ext>` probe (treat any path with a matching `index.*`
        // child as a directory entry).
        for ext in &self.probe_exts {
            let probe = candidate.join(format!("index{ext}"));
            if self.files.contains_key(&probe) {
                return Some(probe);
            }
        }

        None
    }

    fn resolve_raw(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        if !(specifier.starts_with("./") || specifier.starts_with("../")) {
            return None;
        }
        let candidate = normalize_path_lexical(&importer_dir.join(specifier));
        self.files.contains_key(&candidate).then_some(candidate)
    }

    fn resolve_worker(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        if !(specifier.starts_with("./") || specifier.starts_with("../"))
            || specifier.contains(['?', '#'])
        {
            return None;
        }
        let candidate = normalize_path_lexical(&importer_dir.join(specifier));
        self.files.contains_key(&candidate).then_some(candidate)
    }

    fn workspace_package_root(&self, _importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
        self.workspace_packages
            .get(specifier)
            .map(|(_entry, package_dir)| package_dir.clone())
    }

    fn read(&self, path: &Path) -> std::result::Result<String, String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("not found in InMemoryResolver: {}", path.display()))
    }
}

/// Walk every page, resolve imports recursively, and collect the concrete
/// function targets used by reachable SDK `Island` boundaries.
///
/// `pages` should be the path representation the caller wants reflected
/// back in [`Island::source_path`]; whatever the resolver returns from
/// [`Resolver::resolve`] is what subsequently appears as the source path
/// of any island found in or beyond that file.
///
/// The returned vector is sorted by `(source_path, component_name)` and
/// deduped by defining function binding before marker collisions are checked.
/// Directive-bearing helper modules remain part of the separate graph
/// metadata even when they contribute no target.
///
/// This is a thin wrapper over [`scan_islands_with_meta`] that drops the
/// [`ScanMeta`] side-channel — kept so the long-standing
/// `scan_islands -> Vec<Island>` contract and every caller / test built
/// on it stay unchanged.
pub fn scan_islands<R: Resolver>(pages: &[PathBuf], resolver: &R) -> ScanResult<IslandsSet> {
    scan_islands_with_meta(pages, resolver).map(|(islands, _meta)| islands)
}

/// Canonicalise `path`, falling back to `path` itself when the filesystem
/// call fails — e.g. a synthetic path in an in-memory test harness that has
/// no real entry on disk. Mirrors `zfb-build`'s `canonical_or_self` so a
/// caller-supplied `first_party_root` lines up with the already-canonicalised
/// `package_dir` a [`Resolver::workspace_package_root`] impl returns.
fn canonicalize_or_self(path: &Path) -> PathBuf {
    let _probe = zfb_types::perf_probe::Scope::new(&zfb_types::perf_probe::ISL_CANON);
    std::fs::canonicalize(path).unwrap_or_else(|_| normalize_path_lexical(path))
}

/// True when `package_dir` — the resolved workspace-package root a scanner
/// edge names — lies inside `first_party_root`.
///
/// Issue #1731 / #2161: an `npm link` / `file:` dependency whose
/// `node_modules/<pkg>` symlink target canonicalises OUTSIDE the first-party
/// boundary is a legitimate external dependency, not a workspace sibling —
/// [`FsResolver::workspace_package_root`] cannot tell the two apart (its only
/// signal is "symlink with no `node_modules` segment in the canonical
/// target"), so the distinction is made here, at the point each candidate
/// edge is about to be inserted. A dropped edge here means the `build.rs`
/// Guard (a) consumers (`materialise_islands_shadow_with_worker_context`,
/// `stage_client_script_preprocessing_with_worker_context`) simply never see
/// it, rather than hard-erroring a valid external-linked dependency.
///
/// `first_party_root: None` disables filtering, preserving the historical
/// behavior for every caller that doesn't pass one (non-build callers, e.g.
/// tests). Callers pass an already-canonicalised root (see
/// [`canonicalize_or_self`]). `package_dir` itself is canonicalised here too
/// (codex review, PR for issue #2161) rather than trusted as-is: the
/// [`Resolver::workspace_package_root`] contract does not require canonical
/// output — [`FsResolver`]'s impl happens to canonicalise, but
/// `InMemoryResolver::with_workspace_package` deliberately preserves whatever
/// lexical spelling a test registers — so comparing a raw, un-normalised
/// `package_dir` (e.g. one containing a `..` segment) against the
/// canonicalised root could misclassify it in either direction.
fn workspace_package_edge_in_scope(package_dir: &Path, first_party_root: Option<&Path>) -> bool {
    match first_party_root {
        None => true,
        Some(root) => canonicalize_or_self(package_dir).starts_with(root),
    }
}

/// Walk ordinary JS/TS module imports from arbitrary roots and return the
/// sorted, deduped resolved module closure.
///
/// This intentionally reuses the same import-edge collector as
/// [`scan_islands_with_meta`] (`import`, `export ... from`, `export *`, and
/// string-literal dynamic `import()`). It does not inspect `"use client"` or
/// collect island metadata; callers use it when they need the esbuild-reachable
/// closure for generated entry roots such as expanded `import.meta.glob`
/// targets.
pub fn scan_reachable_modules<R: Resolver>(
    roots: &[PathBuf],
    resolver: &R,
) -> ScanResult<Vec<PathBuf>> {
    scan_reachable_modules_with_meta(roots, resolver).map(|meta| meta.modules)
}

/// Walk ordinary JS/TS module imports from arbitrary roots while preserving
/// typed terminal `?raw` edges, including those inside discovered worker
/// graphs.
///
/// Raw targets are resolved through [`Resolver::resolve_raw`] and recorded in
/// the returned metadata, but are never put on the DFS stack. This prevents a
/// `foo.js?raw` target from being parsed/executed as a module while still
/// giving shadow materialisers and dev invalidation the original path.
pub fn scan_reachable_modules_with_meta<R: Resolver>(
    roots: &[PathBuf],
    resolver: &R,
) -> ScanResult<ReachableModulesMeta> {
    scan_reachable_modules_with_meta_and_first_party_root(roots, resolver, None)
}

/// Like [`scan_reachable_modules_with_meta`], but scopes every recorded
/// [`WorkspacePackageImportEdge`] to `first_party_root` (issue #2161): an
/// edge whose canonicalised `package_dir` resolves outside `first_party_root`
/// is dropped before insertion instead of being recorded — see
/// [`workspace_package_edge_in_scope`]. `first_party_root: None` disables
/// filtering, matching [`scan_reachable_modules_with_meta`]'s historical
/// behavior.
pub fn scan_reachable_modules_with_meta_and_first_party_root<R: Resolver>(
    roots: &[PathBuf],
    resolver: &R,
    first_party_root: Option<&Path>,
) -> ScanResult<ReachableModulesMeta> {
    scan_reachable_modules_with_spellings(
        roots,
        resolver,
        first_party_root,
        &mut ScanSpellings::default(),
    )
}

/// [`scan_reachable_modules_with_meta_and_first_party_root`] sharing an
/// existing scan's spellings, so a follow-up walk reports the same spelling
/// for a file the earlier walk already reached.
fn scan_reachable_modules_with_spellings<R: Resolver>(
    roots: &[PathBuf],
    resolver: &R,
    first_party_root: Option<&Path>,
    spellings: &mut ScanSpellings,
) -> ScanResult<ReachableModulesMeta> {
    let canonical_first_party_root = first_party_root.map(canonicalize_or_self);
    let mut reachable: BTreeSet<PathBuf> = BTreeSet::new();
    let mut raw_import_edges: BTreeSet<RawImportEdge> = BTreeSet::new();
    // Issue #1703, Guard (a): bare package-name imports reachable from
    // these client-entry roots that resolved through a workspace-package
    // `node_modules` symlink. Per-scan state — the resolver is reused
    // across several client-entry scans, so accumulating this on the
    // resolver itself would leak edges between calls.
    let mut workspace_package_edges: BTreeSet<WorkspacePackageImportEdge> = BTreeSet::new();
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut stack: Vec<PathBuf> = roots
        .iter()
        .map(|root| spellings.spell(resolver, root.clone()))
        .collect();

    while let Some(current) = stack.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        let is_virtual = is_virtual_scan_path(&current);
        if !is_virtual {
            reachable.insert(current.clone());
        }

        if !is_scannable_source(&current) {
            continue;
        }

        let source = resolver
            .read(&current)
            .map_err(|message| ScanError::Resolver {
                path: current.clone(),
                message,
            })?;
        let Some(module) = parse_or_skip(&current, &source)? else {
            continue;
        };
        let importer_dir = current
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let import_edges =
            collect_import_edges(&module).map_err(|message| ScanError::ImportQuery {
                path: current.clone(),
                message,
            })?;
        for edge in import_edges {
            match edge {
                CollectedImportEdge::Module(specifier) => {
                    if let Some(resolved) =
                        resolve_module_edge(resolver, &current, &importer_dir, &specifier)
                    {
                        if let Some(package_dir) =
                            resolver.workspace_package_root(&importer_dir, &specifier)
                        {
                            if workspace_package_edge_in_scope(
                                &package_dir,
                                canonical_first_party_root.as_deref(),
                            ) {
                                workspace_package_edges.insert(WorkspacePackageImportEdge {
                                    importer: current.clone(),
                                    specifier: specifier.clone(),
                                    package_dir,
                                });
                            }
                        }
                        let resolved = spellings.spell(resolver, resolved);
                        if !visited.contains(&resolved) {
                            stack.push(resolved);
                        }
                    }
                }
                CollectedImportEdge::Raw(_) if is_virtual => {
                    warn_virtual_source_construct(&current, "a `?raw` import");
                }
                CollectedImportEdge::Raw(specifier) => {
                    let resolved =
                        resolver
                            .resolve_raw(&importer_dir, &specifier)
                            .ok_or_else(|| ScanError::RawImport {
                                path: current.clone(),
                                specifier: specifier.clone(),
                                message: RAW_RESOLUTION_MISS_MESSAGE.to_string(),
                            })?;
                    raw_import_edges.insert(RawImportEdge {
                        importer: current.clone(),
                        target: resolved,
                    });
                }
                CollectedImportEdge::Url => {}
            }
        }
    }

    let modules: Vec<PathBuf> = reachable.into_iter().collect();
    let worker_discovery = discover_module_workers(
        &modules,
        resolver,
        canonical_first_party_root.as_deref(),
        spellings,
    )?;
    raw_import_edges.extend(worker_discovery.raw_import_edges);
    workspace_package_edges.extend(worker_discovery.workspace_package_edges);
    Ok(ReachableModulesMeta {
        modules,
        raw_import_edges: raw_import_edges.into_iter().collect(),
        module_worker_edges: worker_discovery.worker_edges,
        workspace_package_edges: workspace_package_edges.into_iter().collect(),
    })
}

/// Like [`scan_islands`], but also returns [`ScanMeta`] — side-channel
/// facts gathered during the same single DFS pass that are not
/// themselves islands (today: whether the project uses `<ClientRouter />`,
/// issue #289).
///
/// The DFS is shared with [`scan_islands`]; this is the function that
/// actually does the work.
pub fn scan_islands_with_meta<R: Resolver>(
    pages: &[PathBuf],
    resolver: &R,
) -> ScanResult<(IslandsSet, ScanMeta)> {
    scan_islands_with_meta_and_first_party_root(pages, resolver, None)
}

/// Like [`scan_islands_with_meta`], but scopes every recorded
/// [`WorkspacePackageImportEdge`] to `first_party_root` (issue #2161): an
/// edge whose canonicalised `package_dir` resolves outside `first_party_root`
/// is dropped before insertion instead of being recorded — see
/// [`workspace_package_edge_in_scope`]. `first_party_root: None` disables
/// filtering, matching [`scan_islands_with_meta`]'s historical behavior.
pub fn scan_islands_with_meta_and_first_party_root<R: Resolver>(
    pages: &[PathBuf],
    resolver: &R,
    first_party_root: Option<&Path>,
) -> ScanResult<(IslandsSet, ScanMeta)> {
    let canonical_first_party_root = first_party_root.map(canonicalize_or_self);
    // Keep source ASTs for the separate target-registration pass. This pass
    // never controls graph/resource reachability or directive-bearing roots.
    let mut parsed_modules: BTreeMap<PathBuf, (Module, String)> = BTreeMap::new();
    // Visited file set so cyclic imports terminate.
    let mut visited: HashSet<PathBuf> = HashSet::new();
    // Issue #4480: one spelling per physical file, the caller's first.
    let mut spellings = ScanSpellings::default();
    // DFS stack.
    let mut stack: Vec<PathBuf> = pages
        .iter()
        .map(|page| spellings.spell(resolver, page.clone()))
        .collect();
    // Per-module `<ClientRouter />` opt-in facts (#289, #307), keyed by
    // resolved path — the same key space as `visited`. The cross-module
    // verdict (following `export *` re-export edges) is computed from
    // these once the walk completes.
    let mut client_router_facts: HashMap<PathBuf, ClientRouterFacts> = HashMap::new();
    // Issue #822: count modules that contain a `"use client"`-like
    // substring but contributed no island — likely a misplaced /
    // misspelled directive the empty-islands warning should point at.
    let mut near_miss_candidates: usize = 0;
    // Issue #1387: import-graph edges (importer -> resolved specifier),
    // recorded for EVERY resolved specifier regardless of whether the
    // target was already visited — the later island-reachability walk
    // needs the full edge set, not just the newly-discovered frontier the
    // main DFS stack tracks.
    let mut edges: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    // Typed terminal raw edges, keyed by importer. They participate in the
    // later island-reachability projection but never extend the DFS frontier.
    let mut raw_edges: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    // Issue #1703, Guard (a): bare package-name import edges that resolved
    // through a workspace-package `node_modules` symlink, keyed by
    // importer (specifier, resolved package dir). Mirrors `raw_edges`:
    // recorded for every resolved specifier during the main DFS, then
    // filtered down to the island-reachable subset by the forward walk
    // below. Per-scan state only — never accumulated on the resolver.
    let mut workspace_package_edges: HashMap<PathBuf, Vec<(String, PathBuf)>> = HashMap::new();
    // Per-module "does this file's source contain an `import.meta.glob`
    // call anywhere" fact, recorded once per parsed module (issue #1387).
    let mut glob_by_path: HashMap<PathBuf, bool> = HashMap::new();
    // Resolved paths of every module carrying a valid `"use client"`
    // directive — the roots for the island-reachability walk below.
    let mut island_paths: HashSet<PathBuf> = HashSet::new();

    while let Some(current) = stack.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }

        // Skip files whose extension can't carry a `"use client"` directive
        // the scanner needs to follow. After #139 the resolver follows
        // tsconfig path aliases, so a specifier like `"#data"` can resolve
        // to a `.json` (or `.css`, `.svg`, image/font binary, etc.) — none
        // of those parse as TS/TSX. Treat them as terminal leaves; their
        // imports are not walked further. See issue #141.
        if !is_scannable_source(&current) {
            continue;
        }

        let source = resolver
            .read(&current)
            .map_err(|message| ScanError::Resolver {
                path: current.clone(),
                message,
            })?;

        let Some(module) = parse_or_skip(&current, &source)? else {
            continue;
        };
        parsed_modules.insert(current.clone(), (module.clone(), source.clone()));

        // Directory of the importer — used to resolve this module's own
        // specifiers, both for `<ClientRouter />` fact collection below
        // and for the import walk further down.
        let importer_dir = current
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        // `<ClientRouter />` opt-in fact collection (#289, #307).
        // Gathered for every reachable module, not just `"use client"`
        // files — the import typically lives in an SSR-only layout that
        // carries no directive.
        let cr_facts = collect_client_router_facts(&module, |spec| {
            resolver
                .resolve(&importer_dir, spec)
                .map(|path| spellings.spell(resolver, path))
        });

        // Issue #1387: record whether THIS module's source contains an
        // `import.meta.glob(...)` call anywhere, keyed by its resolved
        // path — consumed by the island-reachability walk after the DFS
        // finishes.
        //
        // Issue #3005: a virtual-module source has no on-disk path, so a
        // glob or `"use client"` directly inside it cannot be staged or
        // shipped — warn and skip rather than recording the synthetic path.
        let is_virtual = is_virtual_scan_path(&current);
        let contains_glob = contains_import_meta_glob(&module);
        if is_virtual && contains_glob {
            warn_virtual_source_construct(&current, "`import.meta.glob`");
        }
        glob_by_path.insert(current.clone(), contains_glob && !is_virtual);

        if is_virtual && has_use_client_directive(&module) {
            warn_virtual_source_construct(&current, "a `\"use client\"` directive");
        } else if has_use_client_directive(&module) {
            // Issue #1387: any module carrying a valid `"use client"`
            // directive is an island-reachability root, regardless of
            // whether it goes on to export a mountable component below —
            // a directive-bearing file that itself calls
            // `import.meta.glob` is exactly the crash scenario #1385
            // describes.
            island_paths.insert(current.clone());
            // A helper-only client module is valid and stays in graph facts.
            // Its exports do not occupy a registration slot.
        } else if has_near_miss_use_client_directive(&module) {
            // Issue #822: the module didn't register a valid directive
            // (so `has_use_client_directive` is false) yet a top-level
            // string-literal statement normalizes to `use client` — a
            // misplaced, mis-cased, or whitespace-malformed directive is
            // the most likely cause. Count it so the caller can keep the
            // loud verify-hint for this genuine near-miss instead of
            // nagging an intentionally island-free project. AST-based, so
            // a `// use client` comment never trips it.
            near_miss_candidates += 1;
        }

        // Walk imports → push resolved paths onto the stack.
        //
        // Bare specifiers are handed to the resolver too. Today's
        // [`FsResolver`] uses them to walk `node_modules/` for
        // pnpm-workspace consumer packages whose source `.tsx` files
        // may carry `"use client"` islands; resolvers that don't care
        // (e.g. [`InMemoryResolver`], or [`FsResolver`] with the
        // workspace probe disabled) return `None` and the specifier is
        // silently skipped, matching the pre-#122 behaviour for
        // genuinely runtime-only specifiers like `vendor-lib/hooks`.
        let import_edges =
            collect_import_edges(&module).map_err(|message| ScanError::ImportQuery {
                path: current.clone(),
                message,
            })?;
        for edge in import_edges {
            match edge {
                CollectedImportEdge::Module(specifier) => {
                    if let Some(resolved) =
                        resolve_module_edge(resolver, &current, &importer_dir, &specifier)
                    {
                        let resolved = spellings.spell(resolver, resolved);
                        // Issue #1387: record the edge regardless of whether
                        // `resolved` was already visited — the island-reachability
                        // walk below needs the full edge set, not just the edges
                        // that happened to extend the DFS frontier.
                        edges
                            .entry(current.clone())
                            .or_default()
                            .push(resolved.clone());
                        // Issue #1703, Guard (a): same "record regardless of
                        // visited" rationale as above. Issue #2161: dropped
                        // here (never recorded) when it resolves outside
                        // `first_party_root`.
                        if let Some(package_dir) =
                            resolver.workspace_package_root(&importer_dir, &specifier)
                        {
                            if workspace_package_edge_in_scope(
                                &package_dir,
                                canonical_first_party_root.as_deref(),
                            ) {
                                workspace_package_edges
                                    .entry(current.clone())
                                    .or_default()
                                    .push((specifier.clone(), package_dir));
                            }
                        }
                        if !visited.contains(&resolved) {
                            stack.push(resolved);
                        }
                    }
                }
                CollectedImportEdge::Raw(_) if is_virtual => {
                    warn_virtual_source_construct(&current, "a `?raw` import");
                }
                CollectedImportEdge::Raw(specifier) => {
                    let resolved =
                        resolver
                            .resolve_raw(&importer_dir, &specifier)
                            .ok_or_else(|| ScanError::RawImport {
                                path: current.clone(),
                                specifier: specifier.clone(),
                                message: RAW_RESOLUTION_MISS_MESSAGE.to_string(),
                            })?;
                    raw_edges.entry(current.clone()).or_default().push(resolved);
                }
                CollectedImportEdge::Url => {}
            }
        }

        client_router_facts.insert(current, cr_facts);
    }

    // Issue #1387: forward walk from every island root over `edges`,
    // collecting every reachable module that contains an
    // `import.meta.glob` call. Deliberately a SEPARATE, smaller walk from
    // the main DFS above (which is rooted at `pages`, a superset that
    // also includes server-only modules never reachable from an island)
    // — reusing its `edges` and `glob_by_path` facts rather than
    // re-parsing anything.
    let mut glob_reachable_from_islands: std::collections::BTreeSet<PathBuf> =
        std::collections::BTreeSet::new();
    // Issue #1404: the FULL island-reachable module set (not just the
    // glob-containing subset) — the shadow's completeness contract. A
    // `BTreeSet` gives sorted + deduped output for free, matching the
    // byte-stable ordering the rest of the scanner's public surface holds.
    let mut island_reachable_modules: std::collections::BTreeSet<PathBuf> =
        std::collections::BTreeSet::new();
    let mut raw_import_edges_from_islands: BTreeSet<RawImportEdge> = BTreeSet::new();
    // Issue #1703, Guard (a): the island-reachable subset of
    // `workspace_package_edges` above, projected by the same forward walk
    // that scopes `raw_import_edges_from_islands` — so a workspace-package
    // import reachable ONLY from server-only code never lands here.
    let mut workspace_package_edges_from_islands: BTreeSet<WorkspacePackageImportEdge> =
        BTreeSet::new();
    let mut island_reach_visited: HashSet<PathBuf> = HashSet::new();
    let mut island_reach_stack: Vec<PathBuf> = island_paths.into_iter().collect();
    while let Some(node) = island_reach_stack.pop() {
        if !island_reach_visited.insert(node.clone()) {
            continue;
        }
        // Issue #3005: a synthetic virtual-module path is traversed for its
        // edges but never recorded — shadow staging fs-copies this set.
        if !is_virtual_scan_path(&node) {
            island_reachable_modules.insert(node.clone());
        }
        if glob_by_path.get(&node).copied().unwrap_or(false) {
            glob_reachable_from_islands.insert(node.clone());
        }
        if let Some(targets) = raw_edges.get(&node) {
            for target in targets {
                raw_import_edges_from_islands.insert(RawImportEdge {
                    importer: node.clone(),
                    target: target.clone(),
                });
            }
        }
        if let Some(targets) = workspace_package_edges.get(&node) {
            for (specifier, package_dir) in targets {
                workspace_package_edges_from_islands.insert(WorkspacePackageImportEdge {
                    importer: node.clone(),
                    specifier: specifier.clone(),
                    package_dir: package_dir.clone(),
                });
            }
        }
        if let Some(children) = edges.get(&node) {
            for child in children {
                if !island_reach_visited.contains(child) {
                    island_reach_stack.push(child.clone());
                }
            }
        }
    }

    let island_reachable_modules: Vec<PathBuf> = island_reachable_modules.into_iter().collect();
    let worker_discovery = discover_module_workers(
        &island_reachable_modules,
        resolver,
        canonical_first_party_root.as_deref(),
        &mut spellings,
    )?;
    raw_import_edges_from_islands.extend(worker_discovery.raw_import_edges);
    workspace_package_edges_from_islands.extend(worker_discovery.workspace_package_edges);

    let (targets, demanded_paths) = registration::discover(resolver, parsed_modules)?;
    let mut meta = ScanMeta {
        uses_client_router: resolve_client_router_usage(&client_router_facts),
        near_miss_candidates,
        glob_reachable_from_islands: glob_reachable_from_islands.into_iter().collect(),
        island_reachable_modules,
        raw_import_edges_from_islands: raw_import_edges_from_islands.into_iter().collect(),
        module_worker_edges_from_islands: worker_discovery.worker_edges,
        workspace_package_edges_from_islands: workspace_package_edges_from_islands
            .into_iter()
            .collect(),
    };
    if !demanded_paths.is_empty() {
        // A demanded target can cross the ordinary package traversal gate.
        // Its imported helper/resource closure still belongs to ScanMeta.
        let extra = scan_reachable_modules_with_spellings(
            &demanded_paths,
            resolver,
            first_party_root,
            &mut spellings,
        )?;
        for path in &extra.modules {
            if is_scannable_source(path) {
                let source = resolver.read(path).map_err(|message| ScanError::Resolver {
                    path: path.clone(),
                    message,
                })?;
                let Some(module) = parse_or_skip(path, &source)? else {
                    continue;
                };
                let importer_dir = path.parent().unwrap_or_else(|| Path::new("."));
                client_router_facts.insert(
                    path.clone(),
                    collect_client_router_facts(&module, |spec| {
                        resolver
                            .resolve(importer_dir, spec)
                            .map(|path| spellings.spell(resolver, path))
                    }),
                );
                if contains_import_meta_glob(&module) {
                    meta.glob_reachable_from_islands.push(path.clone());
                }
            }
        }
        meta.island_reachable_modules.extend(extra.modules);
        meta.raw_import_edges_from_islands
            .extend(extra.raw_import_edges);
        meta.module_worker_edges_from_islands
            .extend(extra.module_worker_edges);
        meta.workspace_package_edges_from_islands
            .extend(extra.workspace_package_edges);
        meta.island_reachable_modules.sort();
        meta.island_reachable_modules.dedup();
        meta.glob_reachable_from_islands.sort();
        meta.glob_reachable_from_islands.dedup();
        meta.raw_import_edges_from_islands.sort();
        meta.raw_import_edges_from_islands.dedup();
        meta.module_worker_edges_from_islands.sort();
        meta.module_worker_edges_from_islands.dedup();
        meta.workspace_package_edges_from_islands.sort();
        meta.workspace_package_edges_from_islands.dedup();
        meta.uses_client_router = resolve_client_router_usage(&client_router_facts);
    }
    Ok((targets, meta))
}

/// Return `true` iff `module`'s source contains at least one
/// `import.meta.glob(...)` call expression anywhere in its body (issue
/// #1387). ANY form counts — eager, lazy/default, dynamic `import()`
/// mode, unsupported options, … — because unlike `zfb-build`'s bundler
/// (which validates the call's arguments since it actually expands the
/// supported eager-literal form), the islands esbuild pipeline does not
/// expand `import.meta.glob` in any form yet: every shape ships the
/// literal call to the browser and throws at hydration.
///
/// Mirrors the visitor shape of zfb-build's `GlobCallCollector`
/// (`crates/zfb-build/src/bundler.rs`) but only needs a presence bit, not
/// byte spans or argument validation.
fn contains_import_meta_glob(module: &Module) -> bool {
    use swc_core::ecma::visit::{Visit, VisitWith};

    struct GlobCallFinder {
        found: bool,
    }

    impl Visit for GlobCallFinder {
        fn visit_call_expr(&mut self, node: &swc_core::ecma::ast::CallExpr) {
            if self.found {
                return;
            }
            if is_import_meta_glob_callee(node) {
                self.found = true;
                return;
            }
            // Recurse so a nested call (e.g. inside an arrow body) is
            // still found.
            node.visit_children_with(self);
        }
    }

    let mut finder = GlobCallFinder { found: false };
    module.visit_with(&mut finder);
    finder.found
}

/// `true` iff `call`'s callee is exactly the `import.meta.glob` member
/// expression — the same callee shape zfb-build's
/// `parse_import_meta_glob_call` matches, minus the argument validation
/// (see [`contains_import_meta_glob`] for why presence alone is enough
/// here).
fn is_import_meta_glob_callee(call: &swc_core::ecma::ast::CallExpr) -> bool {
    use swc_core::ecma::ast::{Callee, Expr, MemberProp, MetaPropKind};

    let Callee::Expr(callee_expr) = &call.callee else {
        return false;
    };
    let Expr::Member(member) = &**callee_expr else {
        return false;
    };
    if !matches!(&member.prop, MemberProp::Ident(i) if i.sym == "glob") {
        return false;
    }
    matches!(&*member.obj, Expr::MetaProp(mp) if mp.kind == MetaPropKind::ImportMeta)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerConstructorKind {
    Worker,
    SharedWorker,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerConstructor {
    kind: WorkerConstructorKind,
    specifier: String,
}

/// Collect the supported literal module-worker constructor shape anywhere in
/// a module. An ordinary `Worker` is collected only when its options object
/// sets `type: "module"`; `SharedWorker` with the same literal `new URL(...)`
/// shape is retained regardless of options so the relevant graph can fail
/// loudly instead of shipping a URL that would 404.
fn resolve_worker_bindings(module: Module) -> (Module, SyntaxContext) {
    let globals = Globals::new();
    GLOBALS.set(&globals, || {
        let unresolved_mark = Mark::new();
        let top_level_mark = Mark::new();
        let program =
            Program::Module(module).apply(swc_resolver(unresolved_mark, top_level_mark, true));
        let module = match program {
            Program::Module(module) => module,
            Program::Script(_) => unreachable!("the scanner parser produced an ES module"),
        };
        (module, SyntaxContext::empty().apply_mark(unresolved_mark))
    })
}

fn collect_worker_constructors(
    module: &Module,
    unresolved_ctxt: SyntaxContext,
) -> Vec<WorkerConstructor> {
    use swc_core::ecma::ast::{
        ExprOrSpread, MemberProp, MetaPropKind, NewExpr, Prop, PropName, PropOrSpread,
    };
    use swc_core::ecma::visit::{Visit, VisitWith};

    fn literal_url_specifier(
        args: &[ExprOrSpread],
        unresolved_ctxt: SyntaxContext,
    ) -> Option<String> {
        let first = args.first()?;
        if first.spread.is_some() {
            return None;
        }
        let Expr::New(url) = &*first.expr else {
            return None;
        };
        if !matches!(&*url.callee, Expr::Ident(ident) if ident.sym == "URL" && ident.ctxt == unresolved_ctxt)
        {
            return None;
        }
        let url_args = url.args.as_ref()?;
        if url_args.len() < 2 || url_args[0].spread.is_some() || url_args[1].spread.is_some() {
            return None;
        }
        let Expr::Lit(Lit::Str(specifier)) = &*url_args[0].expr else {
            return None;
        };
        let Expr::Member(import_meta_url) = &*url_args[1].expr else {
            return None;
        };
        if !matches!(&import_meta_url.prop, MemberProp::Ident(ident) if ident.sym == "url")
            || !matches!(&*import_meta_url.obj, Expr::MetaProp(meta) if meta.kind == MetaPropKind::ImportMeta)
        {
            return None;
        }
        Some(atom_to_string(&specifier.value))
    }

    fn is_module_options(args: &[ExprOrSpread]) -> bool {
        let Some(options) = args.get(1) else {
            return false;
        };
        if options.spread.is_some() {
            return false;
        }
        let Expr::Object(object) = &*options.expr else {
            return false;
        };
        let mut type_is_module = false;
        for property in &object.props {
            let PropOrSpread::Prop(property) = property else {
                return false;
            };
            let Prop::KeyValue(property) = &**property else {
                return false;
            };
            let is_type = match &property.key {
                PropName::Ident(ident) => ident.sym == "type",
                PropName::Str(value) => value.value == *"type",
                PropName::Computed(computed) => match &*computed.expr {
                    Expr::Lit(Lit::Str(value)) => value.value == *"type",
                    _ => return false,
                },
                _ => false,
            };
            if is_type {
                // Object-literal evaluation is last-write-wins. Tracking the
                // effective value avoids accepting
                // `{ type: "module", type: "classic" }`.
                type_is_module = matches!(
                    &*property.value,
                    Expr::Lit(Lit::Str(value)) if value.value == *"module"
                );
            }
        }
        type_is_module
    }

    struct Collector {
        unresolved_ctxt: SyntaxContext,
        constructors: Vec<WorkerConstructor>,
    }

    impl Visit for Collector {
        fn visit_new_expr(&mut self, node: &NewExpr) {
            let kind = match &*node.callee {
                Expr::Ident(ident)
                    if ident.sym == "Worker" && ident.ctxt == self.unresolved_ctxt =>
                {
                    Some(WorkerConstructorKind::Worker)
                }
                Expr::Ident(ident)
                    if ident.sym == "SharedWorker" && ident.ctxt == self.unresolved_ctxt =>
                {
                    Some(WorkerConstructorKind::SharedWorker)
                }
                _ => None,
            };
            if let (Some(kind), Some(args)) = (kind, node.args.as_deref()) {
                if let Some(specifier) = literal_url_specifier(args, self.unresolved_ctxt) {
                    if kind == WorkerConstructorKind::SharedWorker || is_module_options(args) {
                        self.constructors
                            .push(WorkerConstructor { kind, specifier });
                    }
                }
            }
            node.visit_children_with(self);
        }
    }

    let mut collector = Collector {
        unresolved_ctxt,
        constructors: Vec::new(),
    };
    module.visit_with(&mut collector);
    collector.constructors
}

fn path_is_inside_node_modules(path: &Path) -> bool {
    has_node_modules_segment(path)
}

#[derive(Default)]
struct ModuleWorkerDiscovery {
    worker_edges: Vec<ModuleWorkerEdge>,
    raw_import_edges: Vec<RawImportEdge>,
    workspace_package_edges: Vec<WorkspacePackageImportEdge>,
}

fn collect_global_require_specifiers(
    module: &Module,
    unresolved_ctxt: SyntaxContext,
) -> Vec<String> {
    use swc_core::ecma::visit::{Visit, VisitWith};

    struct Collector {
        unresolved_ctxt: SyntaxContext,
        specifiers: Vec<String>,
    }
    impl Visit for Collector {
        fn visit_call_expr(&mut self, node: &swc_core::ecma::ast::CallExpr) {
            let is_require = matches!(
                &node.callee,
                Callee::Expr(callee)
                    if matches!(&**callee, Expr::Ident(ident)
                        if ident.sym == "require" && ident.ctxt == self.unresolved_ctxt)
            );
            if is_require {
                if let Some(argument) = node.args.first() {
                    if argument.spread.is_none() {
                        if let Expr::Lit(Lit::Str(value)) = &*argument.expr {
                            let specifier = atom_to_string(&value.value);
                            if query_suffix(&specifier).is_none() {
                                self.specifiers.push(specifier);
                            }
                        }
                    }
                }
            }
            node.visit_children_with(self);
        }
    }

    let mut collector = Collector {
        unresolved_ctxt,
        specifiers: Vec::new(),
    };
    module.visit_with(&mut collector);
    collector.specifiers
}

/// Discover workers from a first-party module closure, then recurse through
/// each worker's own ordinary imports so nested workers are returned too.
///
/// Worker targets are intentionally a separate edge set: they are pushed only
/// onto this private discovery stack and never into the caller's ordinary
/// module closure. Real `node_modules` modules are a documented boundary; zfb
/// does not rewrite or emit third-party-transitive workers.
///
/// `first_party_root` (already canonicalised by the caller, or `None`)
/// scopes recorded [`WorkspacePackageImportEdge`]s to the first-party
/// boundary — issue #2161. This is the third of the scanner's three edge-
/// insertion sites; its edges merge into both [`scan_reachable_modules_with_meta`]'s
/// and [`scan_islands_with_meta`]'s public results, so a worker-imported
/// external link must be filtered here too, not just at the other two sites.
fn discover_module_workers<R: Resolver>(
    roots: &[PathBuf],
    resolver: &R,
    first_party_root: Option<&Path>,
    spellings: &mut ScanSpellings,
) -> ScanResult<ModuleWorkerDiscovery> {
    let mut found: BTreeSet<ModuleWorkerEdge> = BTreeSet::new();
    let mut raw_import_edges: BTreeSet<RawImportEdge> = BTreeSet::new();
    // Issue #1703, Guard (a): per-scan accumulator, mirroring
    // `raw_import_edges` above — never accumulated on the resolver itself.
    let mut workspace_package_edges: BTreeSet<WorkspacePackageImportEdge> = BTreeSet::new();
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut stack: Vec<PathBuf> = roots
        .iter()
        .map(|root| spellings.spell(resolver, root.clone()))
        .collect();

    while let Some(current) = stack.pop() {
        if !visited.insert(current.clone())
            || !is_scannable_source(&current)
            || path_is_inside_node_modules(&current)
        {
            continue;
        }
        let source = resolver
            .read(&current)
            .map_err(|message| ScanError::Resolver {
                path: current.clone(),
                message,
            })?;
        let Some(module) = parse_or_skip(&current, &source)? else {
            continue;
        };
        let (module, unresolved_ctxt) = resolve_worker_bindings(module);
        let importer_dir = current
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        // Issue #3005: a worker edge's importer is rewritten on disk
        // downstream, which a synthetic virtual-module path cannot be.
        let is_virtual = is_virtual_scan_path(&current);
        let constructors = collect_worker_constructors(&module, unresolved_ctxt);
        if is_virtual && !constructors.is_empty() {
            warn_virtual_source_construct(&current, "a module-worker constructor");
        }

        for constructor in constructors.into_iter().filter(|_| !is_virtual) {
            if constructor.kind == WorkerConstructorKind::SharedWorker {
                return Err(ScanError::SharedWorker {
                    path: current.clone(),
                    specifier: constructor.specifier,
                });
            }
            let source_path = resolver
                .resolve_worker(&importer_dir, &constructor.specifier)
                .ok_or_else(|| ScanError::ModuleWorker {
                    path: current.clone(),
                    specifier: constructor.specifier.clone(),
                    message: "the URL must name an existing exact project-local relative file; extension probing, query/fragment suffixes, absolute paths, and bare specifiers are not supported".to_string(),
                })?;
            if path_is_inside_node_modules(&source_path) || !is_scannable_source(&source_path) {
                return Err(ScanError::ModuleWorker {
                    path: current.clone(),
                    specifier: constructor.specifier,
                    message: format!(
                        "resolved target {} is not a first-party JS/TS source; worker entries under node_modules are not traversed",
                        source_path.display()
                    ),
                });
            }
            let source_path = spellings.spell(resolver, source_path);
            found.insert(ModuleWorkerEdge {
                importer: current.clone(),
                source_path: source_path.clone(),
            });
            if !visited.contains(&source_path) {
                stack.push(source_path);
            }
        }

        let import_edges =
            collect_import_edges(&module).map_err(|message| ScanError::ImportQuery {
                path: current.clone(),
                message,
            })?;
        for edge in import_edges {
            match edge {
                CollectedImportEdge::Module(specifier) => {
                    if let Some(resolved) =
                        resolve_module_edge(resolver, &current, &importer_dir, &specifier)
                    {
                        if let Some(package_dir) =
                            resolver.workspace_package_root(&importer_dir, &specifier)
                        {
                            if workspace_package_edge_in_scope(&package_dir, first_party_root) {
                                workspace_package_edges.insert(WorkspacePackageImportEdge {
                                    importer: current.clone(),
                                    specifier: specifier.clone(),
                                    package_dir,
                                });
                            }
                        }
                        let resolved = spellings.spell(resolver, resolved);
                        if !visited.contains(&resolved) {
                            stack.push(resolved);
                        }
                    }
                }
                CollectedImportEdge::Raw(_) if is_virtual => {
                    warn_virtual_source_construct(&current, "a `?raw` import");
                }
                CollectedImportEdge::Raw(specifier) => {
                    let target =
                        resolver
                            .resolve_raw(&importer_dir, &specifier)
                            .ok_or_else(|| ScanError::RawImport {
                                path: current.clone(),
                                specifier: specifier.clone(),
                                message: RAW_RESOLUTION_MISS_MESSAGE.to_string(),
                            })?;
                    raw_import_edges.insert(RawImportEdge {
                        importer: current.clone(),
                        target,
                    });
                }
                CollectedImportEdge::Url => {}
            }
        }
        for specifier in collect_global_require_specifiers(&module, unresolved_ctxt) {
            if let Some(resolved) = resolver.resolve(&importer_dir, &specifier) {
                let resolved = spellings.spell(resolver, resolved);
                if !visited.contains(&resolved) {
                    stack.push(resolved);
                }
            }
        }
    }
    Ok(ModuleWorkerDiscovery {
        worker_edges: found.into_iter().collect(),
        raw_import_edges: raw_import_edges.into_iter().collect(),
        workspace_package_edges: workspace_package_edges.into_iter().collect(),
    })
}

/// Bare specifier of the `@takazudo/zfb-runtime` barrel package.
const ZFB_RUNTIME_SPECIFIER: &str = "@takazudo/zfb-runtime";

/// Bare specifier of the client-router subpath. Importing this for its
/// side effect is what registers the View Transitions runtime (`init()`).
const ZFB_RUNTIME_CLIENT_ROUTER_SPECIFIER: &str = "@takazudo/zfb-runtime/client-router";

/// The named export the `<ClientRouter />` API is published under.
const CLIENT_ROUTER_EXPORT: &str = "ClientRouter";

/// Per-module facts the `<ClientRouter />` opt-in detection needs
/// (issues #289, #307).
///
/// Gathered once per reachable module by [`collect_client_router_facts`]
/// during the shared DFS in [`scan_islands_with_meta`]; the project-wide
/// verdict — which has to follow `export *` re-export edges across
/// modules — is computed afterwards by [`resolve_client_router_usage`].
#[derive(Default)]
struct ClientRouterFacts {
    /// The module on its own conclusively opts the project into
    /// `<ClientRouter />`: a named `ClientRouter` import / re-export from
    /// the `@takazudo/zfb-runtime` barrel, or any pull-in of the
    /// `@takazudo/zfb-runtime/client-router` subpath.
    direct_hit: bool,
    /// The module has a (non-type) `export * from "@takazudo/zfb-runtime"`
    /// — it re-exports the runtime *barrel*, so it is itself a
    /// "runtime-barrel proxy".
    reexports_runtime_barrel: bool,
    /// Resolved paths of every (non-type) `export * from "<local>"`.
    /// These are the edges followed transitively to grow the proxy set:
    /// a module that `export *`s a proxy is itself a proxy.
    star_reexport_targets: Vec<PathBuf>,
    /// Resolved paths from which this module pulls a (non-type) named
    /// `ClientRouter` binding — `import { ClientRouter [as X] } from
    /// "<local>"` or `export { ClientRouter [as X] } from "<local>"`.
    /// If any such path is a runtime-barrel proxy, the project uses
    /// `<ClientRouter />` (issue #307).
    client_router_pulls: Vec<PathBuf>,
}

/// Gather the per-module [`ClientRouterFacts`] for one module.
///
/// `resolve` maps a module specifier to the same resolved [`PathBuf`] key
/// the DFS `visited` set uses, so the local proxy modules and the paths
/// recorded here share a single key space.
///
/// **Direct opt-in** (`direct_hit`) — conclusive on its own — covers:
///
/// - Anything pulling in the `@takazudo/zfb-runtime/client-router`
///   subpath directly: a plain `import`, a side-effect `import "…"`, a
///   named re-export `export { … } from "…"`, or `export * from "…"`.
/// - A named `ClientRouter` binding imported from — or re-exported out
///   of — the `@takazudo/zfb-runtime` barrel. Renamed forms
///   (`import { ClientRouter as CR }`) match on the *imported* name, not
///   the local binding.
///
/// **Cross-module opt-in** — issue #307. A project can reach
/// `<ClientRouter />` through a local barrel: `src/lib/runtime.ts` does
/// `export * from "@takazudo/zfb-runtime"`, and app code then does
/// `import { ClientRouter } from "../lib/runtime"`. Neither module is a
/// direct hit, so this function records the structural facts
/// (`reexports_runtime_barrel`, `star_reexport_targets`,
/// `client_router_pulls`) and [`resolve_client_router_usage`] computes
/// the transitive verdict after the DFS finishes.
///
/// A bare `import * as rt from "…"` namespace import — and its
/// export-side mirror `export * as rt from "…"` — is intentionally NOT a
/// trigger and NOT a proxy edge: it cannot be tied to `ClientRouter`
/// without member-expression analysis, and treating it as one would risk
/// shipping the runtime to projects that never touch `<ClientRouter />`
/// (issue #289 acceptance criterion 2 — zero new bytes for non-users).
///
/// TypeScript type-only forms are skipped entirely — `import type { … }`,
/// per-specifier `{ type ClientRouter }`, `export type { … }`, and a
/// type-only `export type * from "…"`. They are compile-time-erased (zero
/// runtime code), so counting them would ship the client-router runtime
/// to a consumer that only references `ClientRouter` as a type, again
/// breaking acceptance criterion 2.
///
/// The `@takazudo/zfb-runtime/client-router` subpath is a side-effect
/// entrypoint: importing it runs `init()` at module-eval time (see issue
/// #289 Background). Any import of that subpath — even for a non-router
/// helper like `navigate`/`prefetch` — opts the project into the runtime,
/// so detection on the subpath is deliberately not narrowed to
/// `ClientRouter`.
///
/// Accepted over-approximation: if a runtime-barrel proxy *also* declares
/// its own export named `ClientRouter` (a local `export const/function`
/// or a named re-export from a non-runtime module), an explicit export
/// shadows the `export *` re-export under ES module semantics — so a
/// `ClientRouter` pull from that barrel would not bind the runtime's
/// `ClientRouter`. This detection does not track that shadowing and would
/// still treat the pull as a trigger. The miss is benign: the only cost
/// is shipping a few unused KB of runtime to a project that named its own
/// component `ClientRouter` inside a barrel re-exporting the zfb runtime —
/// an extraordinarily unlikely shape — never a broken build. Contrast the
/// issue #307 false *negative* this function fixes, which left a genuinely
/// used runtime un-bundled. Same trade-off the unused-import note on
/// [`ScanMeta::uses_client_router`] already accepts.
fn collect_client_router_facts(
    module: &Module,
    mut resolve: impl FnMut(&str) -> Option<PathBuf>,
) -> ClientRouterFacts {
    let mut facts = ClientRouterFacts::default();
    for item in &module.body {
        let ModuleItem::ModuleDecl(decl) = item else {
            continue;
        };
        match decl {
            ModuleDecl::Import(import_decl) => {
                // `import type { … }` is erased at compile time — no
                // runtime code, so it can never opt into the runtime.
                if import_decl.type_only {
                    continue;
                }
                let src = &import_decl.src.value;
                if *src == *ZFB_RUNTIME_CLIENT_ROUTER_SPECIFIER {
                    facts.direct_hit = true;
                    continue;
                }
                let is_runtime_barrel = *src == *ZFB_RUNTIME_SPECIFIER;
                for spec in &import_decl.specifiers {
                    // Namespace (`import * as rt`) and default imports
                    // cannot be tied to `ClientRouter` — skip them.
                    let ImportSpecifier::Named(named) = spec else {
                        continue;
                    };
                    // Per-specifier `{ type ClientRouter }` is erased.
                    if named.is_type_only {
                        continue;
                    }
                    // `imported` is `Some` for renamed imports
                    // (`{ ClientRouter as CR }`); `None` means the local
                    // binding IS the imported name.
                    let imported = match &named.imported {
                        Some(name) => module_export_name(name),
                        None => named.local.sym.to_string(),
                    };
                    if imported != CLIENT_ROUTER_EXPORT {
                        continue;
                    }
                    if is_runtime_barrel {
                        facts.direct_hit = true;
                    } else if let Some(path) = resolve(&atom_to_string(src)) {
                        // `ClientRouter` pulled from a non-runtime
                        // specifier — a trigger only if that module turns
                        // out to be a runtime-barrel proxy (#307).
                        facts.client_router_pulls.push(path);
                    }
                }
            }
            ModuleDecl::ExportNamed(named) => {
                // `export type { … }` is erased at compile time.
                if named.type_only {
                    continue;
                }
                let Some(src) = &named.src else {
                    // `export { … }` with no `from` is a local re-export,
                    // not a module pull-in.
                    continue;
                };
                let src = &src.value;
                if *src == *ZFB_RUNTIME_CLIENT_ROUTER_SPECIFIER {
                    facts.direct_hit = true;
                    continue;
                }
                let is_runtime_barrel = *src == *ZFB_RUNTIME_SPECIFIER;
                for spec in &named.specifiers {
                    // `export * as ns from "…"` is a namespace re-export
                    // (the export-side mirror of `import * as`) — not a
                    // `ClientRouter` pull. Default re-exports likewise.
                    let ExportSpecifier::Named(export_named) = spec else {
                        continue;
                    };
                    // Per-specifier `{ type ClientRouter }` is erased.
                    if export_named.is_type_only {
                        continue;
                    }
                    // `orig` is the name in the source module.
                    if module_export_name(&export_named.orig) != CLIENT_ROUTER_EXPORT {
                        continue;
                    }
                    if is_runtime_barrel {
                        facts.direct_hit = true;
                    } else if let Some(path) = resolve(&atom_to_string(src)) {
                        facts.client_router_pulls.push(path);
                    }
                }
            }
            ModuleDecl::ExportAll(all) => {
                // `export type * from "…"` is compile-time-erased — never
                // a runtime pull, never a proxy edge.
                if all.type_only {
                    continue;
                }
                let src = &all.src.value;
                if *src == *ZFB_RUNTIME_CLIENT_ROUTER_SPECIFIER {
                    facts.direct_hit = true;
                } else if *src == *ZFB_RUNTIME_SPECIFIER {
                    // `export * from "@takazudo/zfb-runtime"` — this
                    // module re-exports the runtime barrel: it is a proxy.
                    facts.reexports_runtime_barrel = true;
                } else if let Some(path) = resolve(&atom_to_string(src)) {
                    // `export * from "<local>"` — a proxy-set edge,
                    // resolved transitively after the DFS.
                    facts.star_reexport_targets.push(path);
                }
            }
            _ => {}
        }
        // A direct hit is conclusive for this module — and the project
        // verdict short-circuits on any direct hit — so the remaining
        // declarations (and their resolver calls) cannot change the
        // outcome. Stop scanning, matching the pre-#307 early return.
        if facts.direct_hit {
            break;
        }
    }
    facts
}

/// Compute the project-wide `<ClientRouter />` verdict from the per-module
/// [`ClientRouterFacts`] gathered during the scan (issues #289, #307).
///
/// A `direct_hit` on any reachable module is conclusive. Otherwise the
/// project still opts in when a `ClientRouter` name is pulled from a
/// *runtime-barrel proxy* — a module that transitively re-exports
/// `@takazudo/zfb-runtime` through one or more `export *` hops.
///
/// The proxy set is grown to a fixpoint with a worklist that re-scans
/// every module each pass and only ever *adds* modules. That terminates
/// even when barrels `export *` each other cyclically: a pass either
/// flips at least one new module into the set or makes no change and the
/// loop ends.
fn resolve_client_router_usage(facts: &HashMap<PathBuf, ClientRouterFacts>) -> bool {
    if facts.values().any(|f| f.direct_hit) {
        return true;
    }
    // Seed with the modules that directly re-export the runtime barrel,
    // then follow `export *` edges until the set stops growing.
    let mut proxies: HashSet<PathBuf> = facts
        .iter()
        .filter(|(_, f)| f.reexports_runtime_barrel)
        .map(|(path, _)| path.clone())
        .collect();
    loop {
        let mut changed = false;
        for (path, f) in facts {
            if proxies.contains(path) {
                continue;
            }
            if f.star_reexport_targets
                .iter()
                .any(|target| proxies.contains(target))
            {
                proxies.insert(path.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    facts.values().any(|f| {
        f.client_router_pulls
            .iter()
            .any(|path| proxies.contains(path))
    })
}

/// Extract the textual name from a [`ModuleExportName`] (an identifier or
/// a string-literal export name).
fn module_export_name(name: &ModuleExportName) -> String {
    match name {
        ModuleExportName::Ident(id) => id.sym.to_string(),
        ModuleExportName::Str(s) => atom_to_string(&s.value),
    }
}

/// File-name prefix of [`FsResolver::with_virtual_modules`]'s synthetic
/// paths. Deliberately distinct from the plugin resolver's `.zfb-virtual-`
/// on-disk temp class (`IN_PROJECT_TEMP_CLASSES` in `esbuild.rs`).
const VIRTUAL_SCAN_PREFIX: &str = ".zfb-virtual-scan-";
const VIRTUAL_SCAN_SUFFIX: &str = ".tsx";

/// `<project_root>/.zfb-virtual-scan-<encoded>.tsx`. The encoding keeps
/// ASCII alphanumerics and `-`, and writes every other byte as `_xx` hex, so
/// it is injective and [`virtual_scan_specifier`] can decode it.
fn virtual_scan_path(project_root: &Path, specifier: &str) -> PathBuf {
    let mut name = String::from(VIRTUAL_SCAN_PREFIX);
    for byte in specifier.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' {
            name.push(byte as char);
        } else {
            name.push_str(&format!("_{byte:02x}"));
        }
    }
    name.push_str(VIRTUAL_SCAN_SUFFIX);
    project_root.join(name)
}

/// Whether `path` is a synthetic virtual-module scan path. These are
/// traversed for edges but never enter a disk-backed [`ScanMeta`] /
/// [`ReachableModulesMeta`] set, since downstream consumers copy or read
/// those paths from disk.
fn is_virtual_scan_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.starts_with(VIRTUAL_SCAN_PREFIX) && name.ends_with(VIRTUAL_SCAN_SUFFIX)
        })
}

/// Decode the original specifier from a synthetic path, for diagnostics.
fn virtual_scan_specifier(path: &Path) -> String {
    let fallback = || path.display().to_string();
    let Some(encoded) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(VIRTUAL_SCAN_PREFIX))
        .and_then(|name| name.strip_suffix(VIRTUAL_SCAN_SUFFIX))
    else {
        return fallback();
    };
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut iter = encoded.bytes();
    while let Some(byte) = iter.next() {
        if byte == b'_' {
            let hex: Vec<u8> = iter.by_ref().take(2).collect();
            match std::str::from_utf8(&hex)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                Some(decoded) => bytes.push(decoded),
                None => return fallback(),
            }
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| fallback())
}

/// Warn that `construct` appears directly inside a virtual module's source,
/// where it cannot be honoured because the source has no on-disk path.
fn warn_virtual_source_construct(path: &Path, construct: &str) {
    tracing::warn!(
        "{construct} directly inside plugin virtual module {:?} is ignored by the islands \
         scanner; move the code to a file and re-export it from the virtual module",
        virtual_scan_specifier(path),
    );
}

/// Resolve an ordinary module edge for all three DFS loops.
///
/// Inside a virtual-module source only relative imports and tsconfig-aliased
/// ones are followed (issue #3005): a bare import that lands in
/// `node_modules`, a workspace package, or another virtual module stays
/// skipped, as it was before virtual sources were scanned at all.
fn resolve_module_edge<R: Resolver>(
    resolver: &R,
    importer: &Path,
    importer_dir: &Path,
    specifier: &str,
) -> Option<PathBuf> {
    let resolved = resolver.resolve(importer_dir, specifier)?;
    if is_virtual_scan_path(importer)
        && is_bare_specifier(specifier)
        && (path_is_inside_node_modules(&resolved)
            || is_virtual_scan_path(&resolved)
            || resolver
                .workspace_package_root(importer_dir, specifier)
                .is_some())
    {
        return None;
    }
    Some(resolved)
}

/// Return `true` if `path` has an extension that can plausibly carry a
/// `"use client"` directive that the scanner needs to follow.
///
/// Conservative whitelist: only TS/JS family source extensions. Anything
/// else — `.json`, `.css`, `.svg`, image/font binaries, `.md`/`.mdx`, etc.
/// — is a terminal leaf as far as the islands scanner is concerned, and
/// must not be passed to SWC (which would parse it as TS and crash; see
/// issue #141).
///
/// Files with no extension at all are also skipped: real source files in
/// this codebase always carry an extension, and an unknown leaf is safer
/// to skip than to feed to SWC.
///
/// The match is ASCII-case-insensitive so that on case-insensitive
/// filesystems (macOS default, Windows) a `Foo.TSX` file is still
/// recognised — pre-#141 the scanner accepted any extension, so case
/// folding here preserves parity for legitimate source files.
fn is_scannable_source(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts"
    )
}

/// A module [`scan_skipping_unparsable`] left out because it did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnparsableModule {
    /// Path of the module, as the scan spelled it.
    pub path: PathBuf,
    /// SWC's diagnostic, with line and column.
    pub message: String,
}

thread_local! {
    static UNPARSABLE: std::cell::RefCell<Option<Vec<UnparsableModule>>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `scan` so that a module that does not parse is left out of it, with
/// its imports, instead of failing the whole scan, and return the modules
/// left out. `zfb dev` uses this so one file with a syntax error does not
/// drop every island; the caller reports the error. Scans run on the
/// calling thread, so the mode is thread-local.
pub fn scan_skipping_unparsable<T>(scan: impl FnOnce() -> T) -> (T, Vec<UnparsableModule>) {
    let outer = UNPARSABLE.with(|cell| cell.replace(Some(Vec::new())));
    let result = scan();
    let mut skipped = UNPARSABLE
        .with(|cell| cell.replace(outer))
        .unwrap_or_default();
    skipped.dedup();
    UNPARSABLE.with(|cell| {
        if let Some(outer) = cell.borrow_mut().as_mut() {
            outer.extend(skipped.iter().cloned());
        }
    });
    (result, skipped)
}

/// [`parse_module`], or `None` for a module that does not parse inside
/// [`scan_skipping_unparsable`].
fn parse_or_skip(path: &Path, source: &str) -> ScanResult<Option<Module>> {
    match parse_module(path, source) {
        Ok(module) => Ok(Some(module)),
        Err(ScanError::Parse { path, message }) => {
            UNPARSABLE.with(|cell| match cell.borrow_mut().as_mut() {
                Some(skipped) => {
                    if !skipped.iter().any(|module| module.path == path) {
                        skipped.push(UnparsableModule { path, message });
                    }
                    Ok(None)
                }
                None => Err(ScanError::Parse { path, message }),
            })
        }
        Err(error) => Err(error),
    }
}

/// Parse a single TS/TSX source string into an SWC [`Module`].
fn parse_module(path: &Path, source: &str) -> ScanResult<Module> {
    let _probe = zfb_types::perf_probe::Scope::new(&zfb_types::perf_probe::ISL_PARSE);
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(
        FileName::Real(path.to_path_buf()).into(),
        source.to_string(),
    );
    let lexer = Lexer::new(
        Syntax::Typescript(TsSyntax {
            tsx: true,
            decorators: false,
            dts: false,
            no_early_errors: false,
            disallow_ambiguous_jsx_like: false,
        }),
        EsVersion::Es2022,
        StringInput::from(&*fm),
        None,
    );
    let mut parser = Parser::new_from(lexer);
    parser.parse_module().map_err(|e| ScanError::Parse {
        path: path.to_path_buf(),
        message: describe_parse_error(&cm, &e),
    })
}

/// Return true iff the module's leading directive prologue contains a
/// `"use client"` string-literal expression statement.
///
/// The prologue is scanned greedily: as soon as a non-string-literal
/// expression statement appears, we stop. Other prologue directives (e.g.
/// `"use strict"`) are tolerated.
fn has_use_client_directive(module: &Module) -> bool {
    for item in &module.body {
        let ModuleItem::Stmt(Stmt::Expr(expr_stmt)) = item else {
            // First non-stmt item ends the prologue.
            return false;
        };
        let Expr::Lit(Lit::Str(s)) = &*expr_stmt.expr else {
            // First non-string-literal expression statement ends the
            // prologue.
            return false;
        };
        if s.value == *"use client" {
            return true;
        }
        // Some other directive (e.g. "use strict") — keep looking through
        // the prologue.
    }
    false
}

/// Issue #822: return true iff the module looks like a *near-miss*
/// `"use client"` island — a directive the author clearly intended but
/// that [`has_use_client_directive`] rejected.
///
/// This is the signal the empty-islands report uses to keep its loud
/// warning + verify-hint instead of demoting to a quiet "island-free on
/// purpose" note. Callers should only consult it once
/// [`has_use_client_directive`] has already returned false.
///
/// We scan *every* top-level expression-statement string literal in the
/// module body — not just the leading prologue — and compare a normalized
/// value (lowercased, trimmed, internal whitespace collapsed to a single
/// space) against `use client`. That catches the realistic authoring
/// mistakes:
///
/// - a misplaced directive — `"use client"` after an `import`, so it is
///   no longer in the prologue (`has_use_client_directive` stops at the
///   first non-string statement);
/// - a mis-cased directive — `"Use client"`, `"USE CLIENT"`;
/// - a whitespace-malformed directive — `"use  client"`, `"use client "`.
///
/// Crucially, it works on the parsed AST, not the raw file text, so a
/// `// use client` comment or a `"...use client..."` substring inside an
/// ordinary expression is *not* a false positive — neither is a top-level
/// `ExprStmt(Str)`. False positives matter more than false negatives here:
/// a false positive resurrects exactly the warning #822 is silencing on
/// an intentionally island-free site.
fn has_near_miss_use_client_directive(module: &Module) -> bool {
    for item in &module.body {
        let ModuleItem::Stmt(Stmt::Expr(expr_stmt)) = item else {
            continue;
        };
        let Expr::Lit(Lit::Str(s)) = &*expr_stmt.expr else {
            continue;
        };
        if normalize_directive(&s.value) == "use client" {
            return true;
        }
    }
    false
}

/// Lowercase, trim, and collapse internal whitespace runs to a single
/// space — the normalization used to match malformed `"use client"`
/// directives (issue #822). Returns an owned [`String`]; only ever called
/// on the short directive literals in a module prologue, so the
/// allocation is negligible.
fn normalize_directive(value: &Wtf8Atom) -> String {
    atom_to_string(value)
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Convert a [`Wtf8Atom`] (the SWC AST string type) to a plain [`String`].
///
/// Module specifiers, identifier names, and named-export labels are all
/// real source-text strings that round-trip cleanly through UTF-8; the
/// "lossy" path is only taken for the WTF-8 corner case (unpaired
/// surrogates in JS string literals), which we never see in practice.
fn atom_to_string(value: &Wtf8Atom) -> String {
    value.to_atom_lossy().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CollectedImportEdge {
    Module(String),
    Raw(String),
    Url,
}

fn supported_raw_form(reason: impl AsRef<str>) -> String {
    format!(
        "{}. Only a static default import written as \
         `import text from \"./file.ext?raw\"` or \
         `import href from \"./file.ext?url\"` is supported. Raw targets must \
         be project-local: relative paths and exact first-party tsconfig \
         alias/baseUrl targets are supported. URL targets must be relative. \
         Absolute paths, dynamic imports, named/namespace/side-effect query \
         imports, and additional query parameters are not supported.",
        reason.as_ref()
    )
}

fn query_suffix(specifier: &str) -> Option<&str> {
    specifier.split_once('?').map(|(_, query)| query)
}

/// Collect typed import-style edges. Ordinary JS module edges are traversed;
/// exact `?raw` and relative `?url` default imports become terminal asset
/// edges.
fn collect_import_edges(module: &Module) -> std::result::Result<Vec<CollectedImportEdge>, String> {
    let mut out = Vec::new();
    for item in &module.body {
        let ModuleItem::ModuleDecl(decl) = item else {
            continue;
        };
        match decl {
            ModuleDecl::Import(import_decl) => {
                let specifier = atom_to_string(&import_decl.src.value);
                // `import type { … }` is erased at compile time — the module
                // is never loaded at runtime, so it must not become a DFS edge.
                if import_decl.type_only {
                    if query_suffix(&specifier).is_some() {
                        return Err(supported_raw_form(format!(
                            "type-only import from {specifier:?} is not a runtime default import"
                        )));
                    }
                    continue;
                }
                match query_suffix(&specifier) {
                    None => out.push(CollectedImportEdge::Module(specifier)),
                    Some("raw")
                        if !specifier[..specifier.len() - "raw".len() - 1].contains('?') =>
                    {
                        if import_decl.specifiers.len() != 1
                            || !matches!(import_decl.specifiers[0], ImportSpecifier::Default(_))
                            || import_decl.with.is_some()
                            || import_decl.phase != swc_core::ecma::ast::ImportPhase::Evaluation
                        {
                            return Err(supported_raw_form(format!(
                                "raw import {specifier:?} is not a single static default import"
                            )));
                        }
                        let target = specifier
                            .strip_suffix("?raw")
                            .expect("exact raw query")
                            .to_string();
                        if Path::new(&target).is_absolute() {
                            return Err(supported_raw_form(format!(
                                "raw import target {target:?} is absolute"
                            )));
                        }
                        out.push(CollectedImportEdge::Raw(target));
                    }
                    Some("url")
                        if !specifier[..specifier.len() - "url".len() - 1].contains('?') =>
                    {
                        if import_decl.specifiers.len() != 1
                            || !matches!(import_decl.specifiers[0], ImportSpecifier::Default(_))
                            || import_decl.with.is_some()
                            || import_decl.phase != swc_core::ecma::ast::ImportPhase::Evaluation
                        {
                            return Err(supported_raw_form(format!(
                                "URL import {specifier:?} is not a single static default import"
                            )));
                        }
                        let target = specifier.strip_suffix("?url").expect("exact URL query");
                        if Path::new(target).is_absolute()
                            || !(target.starts_with("./") || target.starts_with("../"))
                        {
                            return Err(supported_raw_form(format!(
                                "URL import target {target:?} is not relative"
                            )));
                        }
                        out.push(CollectedImportEdge::Url);
                    }
                    Some(query) => {
                        return Err(supported_raw_form(format!(
                            "import specifier {specifier:?} uses unsupported query `?{query}`"
                        )));
                    }
                }
            }
            ModuleDecl::TsImportEquals(import_equals) => {
                let swc_core::ecma::ast::TsModuleRef::TsExternalModuleRef(module_ref) =
                    &import_equals.module_ref
                else {
                    continue;
                };
                let specifier = atom_to_string(&module_ref.expr.value);
                if import_equals.is_type_only {
                    if query_suffix(&specifier).is_some() {
                        return Err(supported_raw_form(format!(
                            "type-only import-equals from {specifier:?} is not a runtime module edge"
                        )));
                    }
                    continue;
                }
                if query_suffix(&specifier).is_some() {
                    return Err(supported_raw_form(format!(
                        "TypeScript import-equals from {specifier:?} is not a supported raw default import"
                    )));
                }
                out.push(CollectedImportEdge::Module(specifier));
            }
            ModuleDecl::ExportNamed(named) => {
                let query_source = named.src.as_ref().map(|src| atom_to_string(&src.value));
                // `export type { … } from "…"` is compile-time-erased — not a
                // runtime pull, so it must not become a DFS edge.
                if named.type_only {
                    if let Some(specifier) = query_source.as_deref() {
                        if query_suffix(specifier).is_some() {
                            return Err(supported_raw_form(format!(
                                "type-only re-export from {specifier:?} is not a runtime default import"
                            )));
                        }
                    }
                    continue;
                }
                if let Some(specifier) = query_source {
                    if query_suffix(&specifier).is_some() {
                        return Err(supported_raw_form(format!(
                            "re-export from {specifier:?} is not a default import"
                        )));
                    }
                    out.push(CollectedImportEdge::Module(specifier));
                }
            }
            ModuleDecl::ExportAll(all) => {
                let specifier = atom_to_string(&all.src.value);
                // `export type * from "…"` is compile-time-erased — not a
                // runtime pull, so it must not become a DFS edge.
                if all.type_only {
                    if query_suffix(&specifier).is_some() {
                        return Err(supported_raw_form(format!(
                            "type-only star re-export from {specifier:?} is not a runtime default import"
                        )));
                    }
                    continue;
                }
                if query_suffix(&specifier).is_some() {
                    return Err(supported_raw_form(format!(
                        "star re-export from {specifier:?} is not a default import"
                    )));
                }
                out.push(CollectedImportEdge::Module(specifier));
            }
            _ => {}
        }
    }
    // Issue #1404: string-literal dynamic `import("…")` is a real edge
    // esbuild resolves and bundles (as a code-split chunk), so the scanner
    // MUST follow it too — a `"use client"` island (or a glob-using module)
    // reachable ONLY through a dynamic import was previously invisible to
    // the DFS, leaving it out of the islands bundle (never hydrated) and,
    // post-#1404, out of the shadow's `island_reachable_modules` set (a
    // silent unexpanded-glob hole). Unlike the static declaration forms
    // above, a dynamic import can appear anywhere in the module body, so it
    // needs an AST walk rather than a top-level `module.body` scan. Only the
    // string-literal-argument form is collectable — a computed specifier
    // (`import(pathVar)`) is not statically resolvable and is left for
    // esbuild's own runtime handling, exactly as `import.meta.glob`'s
    // non-literal form is rejected by the expander.
    for specifier in collect_dynamic_import_specifiers(module) {
        if query_suffix(&specifier).is_some() {
            return Err(supported_raw_form(format!(
                "dynamic import of {specifier:?} is not static"
            )));
        }
        out.push(CollectedImportEdge::Module(specifier));
    }
    if let Some(description) = find_unsupported_query_call(module) {
        return Err(supported_raw_form(description));
    }
    Ok(out)
}

/// Find query-bearing dynamic template imports and CommonJS `require` calls.
/// String-literal dynamic imports are already collected above; revisiting one
/// here is harmless because the first error wins.
fn find_unsupported_query_call(module: &Module) -> Option<String> {
    use swc_core::ecma::ast::{CallExpr, Callee, Expr};
    use swc_core::ecma::visit::{Visit, VisitWith};

    fn query_fragment(expr: &Expr) -> Option<String> {
        struct QueryFinder {
            fragment: Option<String>,
        }
        impl Visit for QueryFinder {
            fn visit_str(&mut self, node: &swc_core::ecma::ast::Str) {
                if self.fragment.is_none() {
                    let value = atom_to_string(&node.value);
                    if value.contains('?') {
                        self.fragment = Some(value);
                    }
                }
            }

            fn visit_tpl_element(&mut self, node: &swc_core::ecma::ast::TplElement) {
                if self.fragment.is_none() {
                    let value = node.raw.to_string();
                    if value.contains('?') {
                        self.fragment = Some(value);
                    }
                }
            }
        }

        let mut finder = QueryFinder { fragment: None };
        expr.visit_with(&mut finder);
        finder.fragment
    }

    struct Finder {
        description: Option<String>,
    }
    impl Visit for Finder {
        fn visit_call_expr(&mut self, node: &CallExpr) {
            if self.description.is_some() {
                return;
            }
            let kind = match &node.callee {
                Callee::Import(_) => Some("dynamic import"),
                Callee::Expr(expr) if matches!(&**expr, Expr::Ident(ident) if ident.sym == "require") => {
                    Some("CommonJS require")
                }
                _ => None,
            };
            if let (Some(kind), Some(arg)) = (kind, node.args.first()) {
                let query = query_fragment(&arg.expr);
                if let Some(query) = query {
                    self.description = Some(format!("{kind} of {query:?} is not static"));
                    return;
                }
            }
            node.visit_children_with(self);
        }
    }
    let mut finder = Finder { description: None };
    module.visit_with(&mut finder);
    finder.description
}

/// Backward-compatible test helper exposing only ordinary module specifiers.
#[cfg(test)]
fn collect_import_specifiers(module: &Module) -> Vec<String> {
    collect_import_edges(module)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|edge| match edge {
            CollectedImportEdge::Module(specifier) => Some(specifier),
            CollectedImportEdge::Raw(_) | CollectedImportEdge::Url => None,
        })
        .collect()
}

/// Collect the string-literal specifier of every dynamic `import("…")` call
/// anywhere in `module` (nested inside function bodies, arrow expressions,
/// conditionals, …), in source order. A spread argument or a non-string
/// first argument (a computed specifier) is skipped — only a statically
/// resolvable literal becomes a scanner edge (see [`collect_import_specifiers`]
/// for why dynamic imports are followed at all).
fn collect_dynamic_import_specifiers(module: &Module) -> Vec<String> {
    use swc_core::ecma::ast::{CallExpr, Callee, Expr, Lit};
    use swc_core::ecma::visit::{Visit, VisitWith};

    struct DynImportCollector {
        out: Vec<String>,
    }

    impl Visit for DynImportCollector {
        fn visit_call_expr(&mut self, node: &CallExpr) {
            if matches!(node.callee, Callee::Import(_)) {
                if let Some(arg) = node.args.first() {
                    if arg.spread.is_none() {
                        if let Expr::Lit(Lit::Str(s)) = &*arg.expr {
                            self.out.push(atom_to_string(&s.value));
                        }
                    }
                }
            }
            // Recurse so a dynamic import nested inside this call's
            // arguments / callee is still discovered.
            node.visit_children_with(self);
        }
    }

    let mut collector = DynImportCollector { out: Vec::new() };
    module.visit_with(&mut collector);
    collector.out
}

/// Strip wrapping `(expr)` and TS `expr as T` / `<T>expr` /
/// `expr satisfies T` so identifier matching is robust.
fn unwrap_expr(expr: &Expr) -> &Expr {
    let mut e = expr;
    loop {
        match e {
            Expr::Paren(p) => e = &p.expr,
            Expr::TsAs(a) => e = &a.expr,
            Expr::TsTypeAssertion(a) => e = &a.expr,
            Expr::TsConstAssertion(a) => e = &a.expr,
            Expr::TsSatisfies(s) => e = &s.expr,
            Expr::TsNonNull(n) => e = &n.expr,
            _ => return e,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/proj")
    }

    fn paths(islands: &IslandsSet) -> Vec<(String, String)> {
        islands
            .iter()
            .map(|i| {
                (
                    i.source_path.to_string_lossy().to_string(),
                    i.component_name.clone(),
                )
            })
            .collect()
    }

    /// Create a pnpm-workspace-style symlink at `link` pointing to
    /// `target`. pnpm links workspace members into `node_modules/<pkg>`
    /// as symlinks whose target lives in the workspace tree (outside
    /// `node_modules/`); the scanner uses that symlink-vs-real-dir
    /// distinction to tell workspace packages apart from regular npm
    /// dependencies. Tests that exercise the workspace-probe path
    /// must build the same shape so `is_workspace_package` returns
    /// `true`.
    ///
    /// Unix-only (the suite already runs on Unix in CI; the workspace
    /// symlink shape is what pnpm produces in real consumer projects).
    #[cfg(unix)]
    fn make_workspace_link(target: &Path, link: &Path) {
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent).expect("create link parent");
        }
        std::os::unix::fs::symlink(target, link).expect("symlink workspace package");
    }

    #[test]
    fn detects_use_client_with_double_quotes() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                import { useState } from "vendor-lib/hooks";
                export function Counter() { return null; }

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            paths(&islands),
            vec![(
                "/proj/components/counter.tsx".to_string(),
                "Counter".to_string()
            )]
        );
    }

    #[test]
    fn detects_use_client_with_single_quotes() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#"'use client';
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "Counter");
    }

    #[test]
    fn page_with_no_use_client_imports_yields_empty_set() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ServerOnly } from "../components/server-only";
                export default function Home() { return <ServerOnly/>; }
                "#,
            )
            .with_file(
                root().join("components/server-only.tsx"),
                r#"export function ServerOnly() { return <div/>; }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {:?}", islands);
    }

    #[test]
    fn transitive_imports_reach_use_client() {
        // page → layout → island. The middle hop is server-only, but the
        // scanner must traverse it.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Layout } from "../layouts/main";
                export default function Home() { return <Layout/>; }
                "#,
            )
            .with_file(
                root().join("layouts/main.tsx"),
                r#"import { Counter } from "../components/counter";
                export function Layout() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            paths(&islands),
            vec![(
                "/proj/components/counter.tsx".to_string(),
                "Counter".to_string()
            )]
        );
    }

    // --- `<ClientRouter />` detection (issue #289) ----------------------

    #[test]
    fn client_router_detected_via_named_import_from_runtime_barrel() {
        // The realistic shape: an SSR-only layout imports `ClientRouter`
        // from the `@takazudo/zfb-runtime` barrel and renders it in
        // `<head>`. The layout carries no `"use client"` directive, so
        // detection must work on a plain reachable module.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Layout } from "../layouts/main";
                export default function Home() { return <Layout/>; }
                "#,
            )
            .with_file(
                root().join("layouts/main.tsx"),
                r#"import { ClientRouter } from "@takazudo/zfb-runtime";
                export function Layout() { return <head><ClientRouter/></head>; }
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "no islands expected: {islands:?}");
        assert!(
            meta.uses_client_router,
            "named ClientRouter import from the runtime barrel must be detected"
        );
    }

    #[test]
    fn client_router_detected_via_direct_subpath_import() {
        // The legacy workaround (and anyone importing the subpath
        // directly) — a side-effect import of the client-router subpath.
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"import "@takazudo/zfb-runtime/client-router";
            export default function Home() {}
            "#,
        );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "direct client-router subpath import must be detected"
        );
    }

    #[test]
    fn client_router_detected_via_renamed_named_import() {
        // `import { ClientRouter as CR }` — detection keys off the
        // imported name, not the local binding.
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"import { ClientRouter as CR } from "@takazudo/zfb-runtime";
            export default function Home() { return <CR/>; }
            "#,
        );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "renamed ClientRouter import must be detected on the imported name"
        );
    }

    #[test]
    fn client_router_detected_via_barrel_reexport() {
        // A consumer barrel that re-exports `ClientRouter` out of the
        // runtime — `export { ClientRouter } from "@takazudo/zfb-runtime"`.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ClientRouter } from "../lib/barrel";
                export default function Home() { return <ClientRouter/>; }
                "#,
            )
            .with_file(
                root().join("lib/barrel.tsx"),
                r#"export { ClientRouter } from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "ClientRouter re-export from the runtime barrel must be detected"
        );
    }

    #[test]
    fn client_router_not_detected_when_not_imported() {
        // A project that never imports `ClientRouter` at all must report
        // `uses_client_router = false` (acceptance criterion 2 — the
        // bundler stays byte-identical).
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "no ClientRouter usage → uses_client_router must be false"
        );
    }

    #[test]
    fn client_router_not_detected_for_namespace_import_of_barrel() {
        // `import * as rt from "@takazudo/zfb-runtime"` is intentionally
        // NOT a trigger — it cannot be tied to `ClientRouter` without
        // member-expression analysis, and treating it as one would risk
        // shipping the runtime to non-users.
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"import * as rt from "@takazudo/zfb-runtime";
            export default function Home() {}
            "#,
        );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "bare namespace import of the runtime barrel must not trigger detection"
        );
    }

    #[test]
    fn client_router_not_detected_for_other_named_import() {
        // Importing some OTHER named export from the runtime barrel must
        // not trigger detection.
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"import { someOtherHelper } from "@takazudo/zfb-runtime";
            export default function Home() {}
            "#,
        );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "a non-ClientRouter named import must not trigger detection"
        );
    }

    #[test]
    fn client_router_not_detected_for_type_only_import_declaration() {
        // `import type { ClientRouter } from "…"` is compile-time-erased —
        // it emits zero runtime code, so it must NOT ship the runtime
        // (acceptance criterion 2).
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"import type { ClientRouter } from "@takazudo/zfb-runtime";
            export default function Home() {}
            "#,
        );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "a type-only `import type` of ClientRouter must not trigger detection"
        );
    }

    #[test]
    fn client_router_not_detected_for_inline_type_only_specifier() {
        // `import { type ClientRouter }` — the per-specifier `type` marker
        // erases just this binding; still zero runtime code.
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"import { type ClientRouter } from "@takazudo/zfb-runtime";
            export default function Home() {}
            "#,
        );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "a per-specifier `type ClientRouter` import must not trigger detection"
        );
    }

    #[test]
    fn client_router_not_detected_for_type_only_reexport() {
        // `export type { ClientRouter } from "…"` is compile-time-erased.
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"export type { ClientRouter } from "@takazudo/zfb-runtime";
            export default function Home() {}
            "#,
        );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "a type-only `export type` re-export of ClientRouter must not trigger detection"
        );
    }

    // --- cross-module barrel re-export indirection (issue #307) ---------

    #[test]
    fn client_router_detected_via_local_barrel_reexporting_runtime() {
        // Issue #307 literal scenario: a local barrel `export *`s the
        // whole runtime barrel, and app code imports `ClientRouter` from
        // that local barrel. Neither module is a direct hit on its own.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ClientRouter } from "../lib/runtime";
                export default function Home() { return <ClientRouter/>; }
                "#,
            )
            .with_file(
                root().join("lib/runtime.ts"),
                r#"export * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "ClientRouter imported through a local barrel that `export *`s \
             the runtime barrel must be detected"
        );
    }

    #[test]
    fn client_router_not_detected_when_local_barrel_used_only_for_non_router_helper() {
        // Acceptance criterion 2 (issue #289): a project that re-exports
        // the runtime barrel through a local barrel but only imports a
        // NON-router helper from it must still ship zero new bytes.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { navigate } from "../lib/runtime";
                export default function Home() { navigate("/x"); }
                "#,
            )
            .with_file(
                root().join("lib/runtime.ts"),
                r#"export * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "importing only a non-router helper through a runtime-barrel \
             proxy must not trigger detection"
        );
    }

    #[test]
    fn client_router_detected_via_transitive_barrel_chain() {
        // A multi-hop `export *` chain: app → barrel-a → barrel-b →
        // runtime. The proxy fixpoint must follow every hop.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ClientRouter } from "../lib/a";
                export default function Home() { return <ClientRouter/>; }
                "#,
            )
            .with_file(
                root().join("lib/a.ts"),
                r#"export * from "./b";
                "#,
            )
            .with_file(
                root().join("lib/b.ts"),
                r#"export * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "ClientRouter imported through a transitive `export *` barrel \
             chain must be detected"
        );
    }

    #[test]
    fn client_router_detected_via_renamed_import_through_local_barrel() {
        // `import { ClientRouter as CR }` through a proxy — matched on the
        // imported name, not the local binding.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ClientRouter as CR } from "../lib/runtime";
                export default function Home() { return <CR/>; }
                "#,
            )
            .with_file(
                root().join("lib/runtime.ts"),
                r#"export * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "a renamed ClientRouter import through a runtime-barrel proxy \
             must be detected"
        );
    }

    #[test]
    fn client_router_detected_via_named_reexport_through_local_barrel() {
        // `export { ClientRouter } from "<proxy>"` is the export-side
        // mirror of the import form and must trigger symmetrically.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"export { ClientRouter } from "../lib/runtime";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("lib/runtime.ts"),
                r#"export * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "a named ClientRouter re-export through a runtime-barrel proxy \
             must be detected"
        );
    }

    #[test]
    fn client_router_not_detected_for_namespace_import_through_local_barrel() {
        // `import * as rt from "<proxy>"` cannot be tied to `ClientRouter`
        // — it stays a non-trigger even when the source is a proxy.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import * as rt from "../lib/runtime";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("lib/runtime.ts"),
                r#"export * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "a namespace import of a runtime-barrel proxy must not trigger \
             detection"
        );
    }

    #[test]
    fn client_router_not_detected_for_type_only_import_through_local_barrel() {
        // `import type { ClientRouter } from "<proxy>"` is erased — zero
        // runtime code, so it must not ship the runtime.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import type { ClientRouter } from "../lib/runtime";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("lib/runtime.ts"),
                r#"export * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "a type-only ClientRouter import through a proxy must not \
             trigger detection"
        );
    }

    #[test]
    fn client_router_not_detected_for_type_only_star_reexport_of_runtime() {
        // `export type * from "@takazudo/zfb-runtime"` is compile-time
        // erased — the local barrel is NOT a runtime-barrel proxy.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ClientRouter } from "../lib/runtime";
                export default function Home() { return <ClientRouter/>; }
                "#,
            )
            .with_file(
                root().join("lib/runtime.ts"),
                r#"export type * from "@takazudo/zfb-runtime";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "a type-only `export type *` of the runtime barrel must not \
             make the module a proxy"
        );
    }

    #[test]
    fn client_router_detection_terminates_on_cyclic_barrels() {
        // Two barrels `export *` each other; one also re-exports the
        // runtime barrel. The proxy fixpoint must terminate on the cycle
        // and still reach the correct verdict.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ClientRouter } from "../lib/a";
                export default function Home() { return <ClientRouter/>; }
                "#,
            )
            .with_file(
                root().join("lib/a.ts"),
                r#"export * from "./b";
                export * from "@takazudo/zfb-runtime";
                "#,
            )
            .with_file(
                root().join("lib/b.ts"),
                r#"export * from "./a";
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.uses_client_router,
            "cyclic `export *` barrels must terminate and still detect \
             ClientRouter usage"
        );
    }

    #[test]
    fn client_router_not_detected_for_local_module_with_own_client_router() {
        // A local module that declares its OWN `ClientRouter` and never
        // reaches the runtime barrel is not a proxy — importing that
        // unrelated `ClientRouter` must not ship the runtime.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ClientRouter } from "../lib/widgets";
                export default function Home() { return <ClientRouter/>; }
                "#,
            )
            .with_file(
                root().join("lib/widgets.ts"),
                r#"export function ClientRouter() { return null; }
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            !meta.uses_client_router,
            "importing a same-named `ClientRouter` from a module unrelated \
             to the runtime barrel must not trigger detection"
        );
    }

    #[test]
    fn client_module_registers_only_concrete_boundary_targets() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Foo, Bar, RenamedBaz } from "../components/cluster";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/cluster.tsx"),
                r#""use client";
                export function Foo() {}
                export class Bar {}
                const Baz = () => null;
                export { Baz as RenamedBaz };
                export const Qux = 1;
                export default function Defaulted() {}
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Foo, {}) });
                Island({ children: h(Baz, {}) });
                Island({ children: h(Defaulted, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        let names: Vec<String> = islands.iter().map(|i| i.component_name.clone()).collect();
        // The class and literal helper are unused; only the three concrete
        // function children register. Alias spelling is an access route.
        assert_eq!(
            names,
            vec![
                "Foo".to_string(),
                "RenamedBaz".to_string(),
                "default".to_string(),
            ]
        );
        let markers: Vec<_> = islands
            .iter()
            .map(|island| island.marker_name.as_str())
            .collect();
        assert_eq!(markers, ["Foo", "Baz", "Defaulted"]);
        // All point at the same source path.
        for island in &islands {
            assert_eq!(island.source_path, root().join("components/cluster.tsx"));
        }
    }

    #[test]
    fn use_client_after_use_strict_in_prologue_is_accepted() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use strict";
                "use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
    }

    #[test]
    fn directive_after_a_real_statement_is_not_a_directive() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#"const _ = 1;
                "use client";
                export function Counter() {}
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {:?}", islands);
    }

    #[test]
    fn comments_above_use_client_are_ignored() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#"// SPDX-License-Identifier: MIT
                /* This file runs in the browser. */
                "use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "Counter");
    }

    #[test]
    fn output_is_deterministically_sorted() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { A } from "../components/zeta";
                import { B } from "../components/alpha";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/zeta.tsx"),
                r#""use client";
                export function A() {}
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(A, {}) });
                "#,
            )
            .with_file(
                root().join("components/alpha.tsx"),
                r#""use client";
                export function B() {}
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(B, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            paths(&islands),
            vec![
                ("/proj/components/alpha.tsx".to_string(), "B".to_string()),
                ("/proj/components/zeta.tsx".to_string(), "A".to_string()),
            ]
        );
    }

    #[test]
    fn cyclic_imports_terminate() {
        // a imports b, b imports a — neither uses "use client".
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { A } from "../components/a";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/a.tsx"),
                r#"import { B } from "./b";
                export const A = () => B;
                "#,
            )
            .with_file(
                root().join("components/b.tsx"),
                r#"import { A } from "./a";
                export const B = () => A;
                "#,
            );

        // Should terminate (and yield no islands).
        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty());
    }

    #[test]
    fn dedups_islands_reachable_through_multiple_chains() {
        // page imports both A and B; both pull in the same client island.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { A } from "../components/a";
                import { B } from "../components/b";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/a.tsx"),
                r#"import { Counter } from "./counter";
                export function A() {}
                "#,
            )
            .with_file(
                root().join("components/b.tsx"),
                r#"import { Counter } from "./counter";
                export function B() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {:?}", islands);
        assert_eq!(islands[0].component_name, "Counter");
    }

    #[test]
    fn bare_specifiers_are_skipped_silently() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { useState } from "vendor-lib/hooks";
                import { Counter } from "../components/counter";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        // Must not fail trying to resolve "vendor-lib/hooks".
        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
    }

    #[test]
    fn re_export_from_another_module_is_followed_and_attributed() {
        // A barrel file re-exports a "use client" component. The barrel
        // itself is not a "use client" file — but the scanner must follow
        // the re-export to discover the underlying island.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/index";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/index.tsx"),
                r#"export { Counter } from "./counter";
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            paths(&islands),
            vec![(
                "/proj/components/counter.tsx".to_string(),
                "Counter".to_string()
            )]
        );
    }

    #[test]
    fn fs_resolver_works_against_a_real_tempdir() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let components = dir.path().join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "../components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "Counter");
        // FsResolver canonicalises (resolves symlinks like macOS's
        // `/var` → `/private/var`), so compare against the canonical form
        // of the expected path rather than the join-produced one.
        let expected = components
            .join("counter.tsx")
            .canonicalize()
            .expect("canonicalize");
        assert_eq!(islands[0].source_path, expected);
    }

    /// `moduleResolution: "Bundler"` / NodeNext shape: import specifier
    /// uses `.js` even though the on-disk source is `.tsx`. Without the
    /// TS-family swap the scanner stops at the first such hop and every
    /// transitive `"use client"` island goes missing. See issue #143
    /// (downstream zudo-doc#1355 wave 4).
    #[test]
    fn fs_resolver_swaps_js_specifier_to_tsx_source() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let layouts = dir.path().join("layouts");
        let components = dir.path().join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&layouts).unwrap();
        fs::create_dir_all(&components).unwrap();

        // Page → layout via `.js` specifier (file is `.tsx`).
        fs::write(
            pages.join("home.tsx"),
            r#"import { Layout } from "../layouts/main.js";
            export default function Home() {}
            "#,
        )
        .unwrap();
        // Layout → island via `.js` specifier (file is `.tsx`).
        fs::write(
            layouts.join("main.tsx"),
            r#"import { Counter } from "../components/counter.js";
            export function Layout() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {:?}", islands);
        assert_eq!(islands[0].component_name, "Counter");
        let expected = components
            .join("counter.tsx")
            .canonicalize()
            .expect("canonicalize");
        assert_eq!(islands[0].source_path, expected);
    }

    /// Companion to the `.js` swap test above: the same TS-bundler shape
    /// also writes `.jsx`, `.mjs`, `.cjs` specifiers against `.tsx` /
    /// `.mts` / `.cts` sources. Cover each so a future refactor can't
    /// silently regress one shape.
    #[test]
    fn fs_resolver_swaps_jsx_mjs_cjs_specifiers() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let comps = dir.path().join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&comps).unwrap();

        fs::write(
            pages.join("home.tsx"),
            r#"import { Island } from "@takazudo/zfb";
            import { A } from "../components/a.jsx";
            import { B } from "../components/b.mjs";
            import { C } from "../components/c.cjs";
            export default function Home() { return <><Island><A/></Island><Island><B/></Island><Island><C/></Island></>; }
            "#,
        )
        .unwrap();
        fs::write(
            comps.join("a.tsx"),
            r#""use client"; export function A() {}"#,
        )
        .unwrap();
        fs::write(
            comps.join("b.mts"),
            r#""use client"; export function B() {}"#,
        )
        .unwrap();
        fs::write(
            comps.join("c.cts"),
            r#""use client"; export function C() {}"#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        let names: Vec<String> = islands.iter().map(|i| i.component_name.clone()).collect();
        assert_eq!(
            names,
            vec!["A".to_string(), "B".to_string(), "C".to_string()]
        );
    }

    /// In-memory resolver mirror of [`fs_resolver_swaps_js_specifier_to_tsx_source`].
    /// Without the swap, the layout hop returns `None` and the
    /// transitive island is unreachable.
    #[test]
    fn in_memory_resolver_swaps_js_specifier_to_tsx_source() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Layout } from "../layouts/main.js";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("layouts/main.tsx"),
                r#"import { Counter } from "../components/counter.js";
                export function Layout() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            paths(&islands),
            vec![(
                "/proj/components/counter.tsx".to_string(),
                "Counter".to_string()
            )]
        );
    }

    /// Specifier with a JS extension that does NOT have a TS sibling
    /// must still resolve as the literal `.js` file when present, so the
    /// swap pass cannot accidentally hide a real `.js` source.
    #[test]
    fn fs_resolver_keeps_literal_js_when_no_ts_sibling() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let comps = dir.path().join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&comps).unwrap();

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "../components/counter.js";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            comps.join("counter.js"),
            r#""use client"; export function Counter() {}
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();
        // No counter.ts / counter.tsx — must fall back to the literal .js.

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "Counter");
        let expected = comps
            .join("counter.js")
            .canonicalize()
            .expect("canonicalize");
        assert_eq!(islands[0].source_path, expected);
    }

    /// TS sibling wins over an existing `.js` when both are present —
    /// matches TypeScript's lookup order. Authoring scenario: a stale
    /// build artifact left a `foo.js` next to the live `foo.tsx`; the
    /// scanner must follow the source, not the artifact.
    #[test]
    fn fs_resolver_prefers_tsx_over_js_when_both_exist() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let comps = dir.path().join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&comps).unwrap();

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "../components/counter.js";
            export default function Home() {}
            "#,
        )
        .unwrap();
        // Both siblings exist; the .tsx is the live source.
        fs::write(
            comps.join("counter.tsx"),
            r#""use client"; export function Counter() {}
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();
        fs::write(
            comps.join("counter.js"),
            // Stale artifact — no "use client", different export name.
            r#"export function StaleArtifact() {}"#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {:?}", islands);
        assert_eq!(islands[0].component_name, "Counter");
        let expected = comps
            .join("counter.tsx")
            .canonicalize()
            .expect("canonicalize");
        assert_eq!(islands[0].source_path, expected);
    }

    #[test]
    fn ts_swap_candidates_only_swaps_js_family_extensions() {
        // No extension → no swap.
        assert!(ts_swap_candidates(Path::new("/x/foo")).is_empty());
        // `.ts` / `.tsx` → no swap (already TS).
        assert!(ts_swap_candidates(Path::new("/x/foo.ts")).is_empty());
        assert!(ts_swap_candidates(Path::new("/x/foo.tsx")).is_empty());
        // `.json` / `.css` → no swap.
        assert!(ts_swap_candidates(Path::new("/x/foo.json")).is_empty());
        assert!(ts_swap_candidates(Path::new("/x/foo.css")).is_empty());
        // `.js` → `.ts`, `.tsx` (in that order, matching tsc).
        assert_eq!(
            ts_swap_candidates(Path::new("/x/foo.js")),
            vec![PathBuf::from("/x/foo.ts"), PathBuf::from("/x/foo.tsx")]
        );
        // `.jsx` → `.tsx`.
        assert_eq!(
            ts_swap_candidates(Path::new("/x/foo.jsx")),
            vec![PathBuf::from("/x/foo.tsx")]
        );
        // `.mjs` → `.mts`. Case-insensitive match on the input.
        assert_eq!(
            ts_swap_candidates(Path::new("/x/foo.MJS")),
            vec![PathBuf::from("/x/foo.mts")]
        );
        // `.cjs` → `.cts`.
        assert_eq!(
            ts_swap_candidates(Path::new("/x/foo.cjs")),
            vec![PathBuf::from("/x/foo.cts")]
        );
    }

    /// #5315: `zfb dev` leaves a module that does not parse out of the scan,
    /// with its imports, and keeps the other islands; outside the mode the
    /// scan fails as before.
    #[test]
    fn scan_skipping_unparsable_leaves_out_only_the_broken_module() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                import { label } from "../components/broken";
                export default function Home() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() { return null; }
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            )
            .with_file(
                root().join("components/broken.ts"),
                "import { Hidden } from \"./hidden\";\nexport const label = ;\n",
            )
            .with_file(
                root().join("components/hidden.tsx"),
                "\"use client\";\nexport function Hidden() { return null; }\n",
            );
        let pages = [root().join("pages/home.tsx")];
        let scan = || scan_islands(&pages, &resolver);

        assert!(matches!(scan(), Err(ScanError::Parse { .. })));
        let (result, skipped) = scan_skipping_unparsable(scan);
        assert_eq!(
            paths(&result.expect("the rest scans")),
            vec![(
                "/proj/components/counter.tsx".to_string(),
                "Counter".to_string()
            )]
        );
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!(skipped[0].path, root().join("components/broken.ts"));
        assert!(
            skipped[0].message.starts_with("line 2, column "),
            "{skipped:?}"
        );

        // Nested scans each see their own modules, and the mode ends.
        let ((inner, outer_result), outer) = scan_skipping_unparsable(|| {
            let inner = scan_skipping_unparsable(scan).1;
            (inner, scan())
        });
        assert_eq!(inner, skipped);
        assert!(outer_result.is_ok());
        assert_eq!(outer, skipped);
        assert!(matches!(scan(), Err(ScanError::Parse { .. })));
    }

    #[test]
    fn parse_error_surfaces_with_path_context() {
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/broken.tsx"),
            // Stray `}`: real syntax error.
            r#"export default function() }"#,
        );
        let err = scan_islands(&[root().join("pages/broken.tsx")], &resolver).unwrap_err();
        match err {
            ScanError::Parse { path, message } => {
                assert_eq!(path, root().join("pages/broken.tsx"));
                // #4427: line/column and SWC's message, not its Debug form.
                assert!(message.starts_with("line 1, column 27: "), "{message}");
                assert!(!message.contains("Error {"), "{message}");
            }
            other => unreachable!("expected Parse error, got {other:?}"),
        }
    }

    #[test]
    fn is_bare_specifier_recognises_relative_and_absolute_paths() {
        assert!(is_bare_specifier("vendor-lib"));
        assert!(is_bare_specifier("vendor-lib/hooks"));
        assert!(is_bare_specifier("zfb"));
        assert!(!is_bare_specifier("./layout"));
        assert!(!is_bare_specifier("../components/counter"));
        assert!(!is_bare_specifier("/abs/path"));
    }

    /// pnpm-workspace consumer shape (#122): a page imports a workspace
    /// package by its scoped name. The package's source `.tsx` carries
    /// `"use client"`. The fixture mirrors pnpm's real layout: the
    /// workspace package lives in the workspace tree (`workspace/pkg/`)
    /// and `node_modules/@scope/pkg` is a symlink pointing at it. The
    /// resolver only descends into bare specifiers when this symlink
    /// shape is in place — see codex-review on PR #125.
    /// FsResolver must walk node_modules + read package.json.source to
    /// reach the island.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_resolves_pnpm_workspace_scoped_package() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let consumer = dir.path().join("consumer");
        let pages = consumer.join("pages");
        // Workspace tree (outside node_modules) — pnpm's symlink target.
        let pkg = consumer.join("workspace").join("zfb-blog-islands");
        let pkg_src = pkg.join("src");
        // Symlink that pnpm would create under node_modules.
        let pkg_link = consumer
            .join("node_modules")
            .join("@takazudo")
            .join("zfb-blog-islands");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@takazudo/zfb-blog-islands";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{ "name": "@takazudo/zfb-blog-islands", "source": "src/index.tsx" }"#,
        )
        .unwrap();
        fs::write(
            pkg_src.join("index.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Counter");
        let expected = pkg_src.join("index.tsx").canonicalize().expect("canon");
        assert_eq!(islands[0].source_path, expected);
    }

    /// #5263: a linked package whose `exports["."]` names a file that does
    /// not exist yet (its `dist/` is not built, or is being rebuilt) is left
    /// to the bundler, which reports `Could not resolve "linked"`. The
    /// scanner used to fall back to `src/index.ts` and fail on whatever it
    /// found there — here a `?inline` query, reported against a file that
    /// is not part of the project. The fixture is the issue's repro: an
    /// npm `file:` dependency, which is a symlink like a pnpm workspace link.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_leaves_a_linked_package_with_a_missing_exports_target_to_the_bundler() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let linked = dir.path().join("linked");
        let app = dir.path().join("app");
        fs::create_dir_all(linked.join("src")).unwrap();
        fs::create_dir_all(app.join("pages")).unwrap();
        make_workspace_link(&linked, &app.join("node_modules/linked"));
        fs::write(
            linked.join("package.json"),
            r#"{ "name": "linked", "version": "1.0.0", "type": "module", "exports": { ".": "./dist/index.js" } }"#,
        )
        .unwrap();
        fs::write(
            linked.join("src/index.ts"),
            "import css from './style.css?inline';\nexport const hello = css.length > 0 ? 'hello' : 'empty';\n",
        )
        .unwrap();
        fs::write(linked.join("src/style.css"), "body { color: red }\n").unwrap();
        let page = app.join("pages/index.tsx");
        fs::write(
            &page,
            "import { hello } from 'linked';\nexport default function Home() {\n  return <html lang=\"en\"><body>{hello}</body></html>;\n}\n",
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(std::slice::from_ref(&page), &resolver)
            .expect("the missing exports target is the bundler's to report, not src/index.ts");
        assert!(islands.is_empty(), "got {islands:?}");

        // Once dist/ exists, the scanner reads it, exactly as before.
        fs::create_dir_all(linked.join("dist")).unwrap();
        fs::write(
            linked.join("dist/index.js"),
            "export const hello = 'hello';\n",
        )
        .unwrap();
        let entry = resolver
            .resolve(&app.join("pages"), "linked")
            .expect("the built exports target resolves");
        assert_eq!(entry, linked.join("dist/index.js").canonicalize().unwrap());
    }

    /// Same shape as above but with a subpath specifier
    /// (`@scope/pkg/components/foo`). The workspace package directory
    /// hosts a `components/foo.tsx` that the resolver reaches without
    /// consulting `package.json` exports.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_resolves_pnpm_workspace_subpath_specifier() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let consumer = dir.path().join("consumer");
        let pages = consumer.join("pages");
        // Workspace tree (outside node_modules) — pnpm's symlink target.
        let pkg = consumer.join("workspace").join("zfb-blog-islands");
        let components = pkg.join("components");
        let pkg_link = consumer
            .join("node_modules")
            .join("@takazudo")
            .join("zfb-blog-islands");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@takazudo/zfb-blog-islands/components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Counter");
    }

    /// Walks ancestors when `node_modules/<pkg>` lives several
    /// directories above the importer (mirrors a deep page importer +
    /// hoisted workspace package).
    #[cfg(unix)]
    #[test]
    fn fs_resolver_walks_ancestors_for_node_modules() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("apps/site/pages/blog");
        // Workspace tree (outside node_modules) — pnpm's symlink target.
        let pkg = dir.path().join("workspace").join("zfb-blog-islands");
        let pkg_src = pkg.join("src");
        let pkg_link = dir
            .path()
            .join("node_modules")
            .join("@takazudo")
            .join("zfb-blog-islands");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("post.tsx"),
            r#"import { Counter } from "@takazudo/zfb-blog-islands";
            export default function Post() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{ "name": "@takazudo/zfb-blog-islands", "source": "src/index.tsx" }"#,
        )
        .unwrap();
        fs::write(
            pkg_src.join("index.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("post.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
    }

    /// Falls back to `src/index.<ext>` when no package.json field
    /// points at a real source file — common for un-built workspace
    /// packages that don't bother with a manifest entry.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_falls_back_to_src_index_without_package_json_hint() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let pkg = dir.path().join("workspace").join("ws-pkg");
        let pkg_src = pkg.join("src");
        let pkg_link = dir.path().join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "ws-pkg";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(pkg.join("package.json"), r#"{ "name": "ws-pkg" }"#).unwrap();
        fs::write(
            pkg_src.join("index.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
    }

    /// Bare specifier pointing at a package that does NOT exist on
    /// disk (a bare package import such as `vendor-lib/hooks` or `zfb`)
    /// must return `None` from the resolver — `scan_islands` then
    /// silently skips it without erroring.
    #[test]
    fn fs_resolver_returns_none_for_unknown_bare_specifier() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        fs::create_dir_all(&pages).unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { useState } from "vendor-lib/hooks";
            export default function Home() {}
            "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {islands:?}");
    }

    /// `FsResolver::without_workspace_probe()` opts out of the
    /// pnpm-workspace probe — bare specifiers always return `None`,
    /// matching the pre-#122 behaviour. Useful for the (unlikely) case
    /// where a future caller wants to suppress the probe entirely.
    #[test]
    fn fs_resolver_without_workspace_probe_skips_node_modules_walk() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let pkg_src = dir.path().join("node_modules").join("ws-pkg").join("src");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src).unwrap();

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "ws-pkg";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg_src.join("index.tsx"),
            r#""use client";
            export function Counter() {}
            "#,
        )
        .unwrap();

        let resolver = FsResolver::without_workspace_probe();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {islands:?}");
    }

    /// `package.json` `"source": "src"` (a bare directory, no
    /// `index.tsx` file name in the field) must still resolve via the
    /// directory `index.<ext>` probe — same shape as a relative
    /// `import "./foo"` against a directory.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_probes_directory_index_when_package_json_source_is_a_directory() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let pkg = dir.path().join("workspace").join("ws-pkg");
        let pkg_src = pkg.join("src");
        let pkg_link = dir.path().join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "ws-pkg";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{ "name": "ws-pkg", "source": "src" }"#,
        )
        .unwrap();
        fs::write(
            pkg_src.join("index.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
    }

    /// Subpath specifiers that name a directory must also resolve via
    /// the directory `index.<ext>` probe (`@scope/pkg/components`
    /// pointing at `<pkg_dir>/components/index.tsx`).
    #[cfg(unix)]
    #[test]
    fn fs_resolver_probes_directory_index_for_subpath_specifier() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let pkg = dir.path().join("workspace").join("zfb-blog-islands");
        let components = pkg.join("components");
        let pkg_link = dir
            .path()
            .join("node_modules")
            .join("@takazudo")
            .join("zfb-blog-islands");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@takazudo/zfb-blog-islands/components";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("index.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
    }

    /// `package.json` `exports["./<subpath>"]` redirects a subpath
    /// import into a different on-disk shape (`src/<sub>/index.ts`) —
    /// the common pattern for un-built TypeScript workspace packages
    /// that keep source under `src/`. Without this branch the scanner
    /// would silently miss every subpath island in such a package.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_honours_package_json_exports_for_subpath_specifier() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let consumer = dir.path().join("consumer");
        let pages = consumer.join("pages");
        // Workspace tree (outside node_modules) — pnpm's symlink target.
        let pkg = consumer.join("workspace").join("zudo-doc-v2");
        let pkg_src_doclayout = pkg.join("src").join("doclayout");
        // Symlink that pnpm would create under node_modules.
        let pkg_link = consumer
            .join("node_modules")
            .join("@zudo-doc")
            .join("zudo-doc-v2");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src_doclayout).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        // Page imports the subpath the legacy literal probe would
        // miss: there is no `<pkg_dir>/doclayout` on disk; the actual
        // source lives under `<pkg_dir>/src/doclayout/index.ts` and
        // is reachable only via the `exports` redirect.
        fs::write(
            pages.join("home.tsx"),
            r#"import { DocLayoutWithDefaults } from "@zudo-doc/zudo-doc-v2/doclayout";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{
              "name": "@zudo-doc/zudo-doc-v2",
              "exports": {
                "./doclayout": {
                  "types": "./src/doclayout/index.ts",
                  "default": "./src/doclayout/index.ts"
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pkg_src_doclayout.join("index.ts"),
            r#""use client";
            export function DocLayoutWithDefaults() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(DocLayoutWithDefaults, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "DocLayoutWithDefaults");
        let expected = pkg_src_doclayout
            .join("index.ts")
            .canonicalize()
            .expect("canon");
        assert_eq!(islands[0].source_path, expected);
    }

    /// `exports["./<sub>"]` may also be a bare string (no conditional
    /// shape). The flattener returns it verbatim and the resolver
    /// reaches the redirected source.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_honours_package_json_exports_string_subpath() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let consumer = dir.path().join("consumer");
        let pages = consumer.join("pages");
        let pkg = consumer.join("workspace").join("ws-pkg");
        let pkg_src_sub = pkg.join("src").join("sub");
        let pkg_link = consumer.join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src_sub).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Island } from "@takazudo/zfb";
            import { Counter } from "ws-pkg/sub";
            export default function Home() { return <Island><Counter/></Island>; }
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{
              "name": "ws-pkg",
              "exports": {
                "./sub": "./src/sub/index.ts"
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pkg_src_sub.join("index.ts"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Counter");
    }

    /// When a conditional `exports["./<sub>"]` entry has a `source`
    /// alongside a `default`, the `source` un-built path is preferred
    /// — workspace TypeScript packages keep that field for tools that
    /// (like the islands scanner) must read raw `.ts`/`.tsx` rather
    /// than compiled output.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_prefers_source_over_default_in_exports_conditions() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let consumer = dir.path().join("consumer");
        let pages = consumer.join("pages");
        let pkg = consumer.join("workspace").join("ws-pkg");
        let pkg_src_sub = pkg.join("src").join("sub");
        let pkg_dist_sub = pkg.join("dist").join("sub");
        let pkg_link = consumer.join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg_src_sub).unwrap();
        fs::create_dir_all(&pkg_dist_sub).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Island } from "@takazudo/zfb";
            import { Counter } from "ws-pkg/sub";
            export default function Home() { return <Island><Counter/></Island>; }
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{
              "name": "ws-pkg",
              "exports": {
                "./sub": {
                  "source": "./src/sub/index.ts",
                  "default": "./dist/sub/index.js"
                }
              }
            }"#,
        )
        .unwrap();
        // Both targets exist on disk and both carry "use client" — if
        // the resolver picked `default`, the test would still find an
        // island, just at the wrong path. Assert the source path.
        fs::write(
            pkg_src_sub.join("index.ts"),
            r#""use client";
            export function Counter() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg_dist_sub.join("index.js"),
            r#""use client";
            export function Counter() {}
            "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        let expected = pkg_src_sub.join("index.ts").canonicalize().expect("canon");
        assert_eq!(
            islands[0].source_path, expected,
            "expected src/ path (source condition), got {:?}",
            islands[0].source_path,
        );
    }

    /// The literal-subpath probe still wins when the on-disk shape
    /// matches the import shape — the `exports` lookup is a fallback,
    /// not a replacement for the legacy behaviour.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_subpath_literal_probe_wins_over_exports_when_both_resolve() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let consumer = dir.path().join("consumer");
        let pages = consumer.join("pages");
        let pkg = consumer.join("workspace").join("ws-pkg");
        // Two candidate locations: `<pkg>/components/foo.tsx` (literal)
        // and `<pkg>/src/components/foo.ts` (via exports). The literal
        // probe runs first and must win.
        let components = pkg.join("components");
        let pkg_src_components = pkg.join("src").join("components");
        let pkg_link = consumer.join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();
        fs::create_dir_all(&pkg_src_components).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            pages.join("home.tsx"),
            r#"import { Island } from "@takazudo/zfb";
            import { Foo } from "ws-pkg/components/foo";
            export default function Home() { return <Island><Foo/></Island>; }
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{
              "name": "ws-pkg",
              "exports": {
                "./components/foo": "./src/components/foo.ts"
              }
            }"#,
        )
        .unwrap();
        // Literal target — must be the one the scanner picks.
        fs::write(
            components.join("foo.tsx"),
            r#""use client";
            export function Foo() {}
            "#,
        )
        .unwrap();
        // Exports-redirected target — also has "use client", to make
        // sure the assertion catches a regression where both surface.
        fs::write(
            pkg_src_components.join("foo.ts"),
            r#""use client";
            export function Foo() {}
            "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        let literal = components.join("foo.tsx").canonicalize().expect("canon");
        assert_eq!(islands[0].source_path, literal);
    }

    #[test]
    fn resolve_exports_subpath_handles_string_entry() {
        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { "./sub": "./src/sub/index.ts" } }"#).unwrap();
        assert_eq!(
            resolve_exports_subpath(&json, "sub"),
            Some("./src/sub/index.ts".to_string())
        );
    }

    #[test]
    fn resolve_exports_subpath_prefers_source_then_browser_then_default_then_import() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{ "exports": { "./a": { "source": "S", "browser": "B", "default": "D", "import": "I" } } }"#,
        )
        .unwrap();
        assert_eq!(resolve_exports_subpath(&json, "a"), Some("S".to_string()));

        let json: serde_json::Value = serde_json::from_str(
            r#"{ "exports": { "./a": { "browser": "B", "default": "D", "import": "I" } } }"#,
        )
        .unwrap();
        assert_eq!(resolve_exports_subpath(&json, "a"), Some("B".to_string()));

        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { "./a": { "default": "D", "import": "I" } } }"#)
                .unwrap();
        assert_eq!(resolve_exports_subpath(&json, "a"), Some("D".to_string()));

        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { "./a": { "import": "I" } } }"#).unwrap();
        assert_eq!(resolve_exports_subpath(&json, "a"), Some("I".to_string()));
    }

    #[test]
    fn resolve_exports_subpath_prefers_module_over_default() {
        // `module` is pinned ahead of `default` regardless of the order the
        // author writes the conditions — here `default` is written FIRST yet
        // the `module` target must win. This intentionally diverges from
        // Node's author-controlled condition-order semantics (ESM-only
        // scanner; see `flatten_exports_entry`).
        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { "./a": { "default": "D", "module": "M" } } }"#)
                .unwrap();
        assert_eq!(resolve_exports_subpath(&json, "a"), Some("M".to_string()));
    }

    #[test]
    fn resolve_exports_dot_prefers_module_over_default() {
        // Same `module`-over-`default` precedence through the `"."` path —
        // `default` written first, `module` still wins.
        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { ".": { "default": "D", "module": "M" } } }"#)
                .unwrap();
        assert_eq!(resolve_exports_dot(&json), Some("M".to_string()));

        // And via the dot-condition-object shorthand (no `"./"` keys).
        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { "default": "D", "module": "M" } }"#).unwrap();
        assert_eq!(resolve_exports_dot(&json), Some("M".to_string()));
    }

    #[test]
    fn resolve_exports_dot_prefers_browser_over_default() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{ "exports": { ".": { "types": "./dist/index.d.ts", "browser": "./dist/browser.js", "default": "./dist/index.js" } } }"#,
        )
        .unwrap();
        assert_eq!(
            resolve_exports_dot(&json),
            Some("./dist/browser.js".to_string())
        );
    }

    #[test]
    fn resolve_exports_subpath_returns_none_when_key_missing() {
        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { "./other": "./other.ts" } }"#).unwrap();
        assert_eq!(resolve_exports_subpath(&json, "missing"), None);
    }

    #[test]
    fn resolve_exports_subpath_returns_none_when_no_exports_field() {
        let json: serde_json::Value = serde_json::from_str(r#"{ "name": "foo" }"#).unwrap();
        assert_eq!(resolve_exports_subpath(&json, "anything"), None);
    }

    #[test]
    fn resolve_exports_dot_reads_subpath_map_dot_entry() {
        // The real `@takazudo/zudo-doc` shape: a subpath map whose "."
        // entry is a `{ types, default }` conditional object.
        let json: serde_json::Value = serde_json::from_str(
            r#"{ "exports": { ".": { "types": "./dist/index.d.ts", "default": "./dist/index.js" },
                              "./sub": { "default": "./dist/sub/index.js" } } }"#,
        )
        .unwrap();
        assert_eq!(
            resolve_exports_dot(&json),
            Some("./dist/index.js".to_string())
        );
    }

    #[test]
    fn resolve_exports_dot_handles_shorthand_string_and_array() {
        let string_form: serde_json::Value =
            serde_json::from_str(r#"{ "exports": "./index.js" }"#).unwrap();
        assert_eq!(
            resolve_exports_dot(&string_form),
            Some("./index.js".to_string())
        );

        let array_form: serde_json::Value =
            serde_json::from_str(r#"{ "exports": ["./index.mjs", "./index.js"] }"#).unwrap();
        assert_eq!(
            resolve_exports_dot(&array_form),
            Some("./index.mjs".to_string())
        );
    }

    #[test]
    fn resolve_exports_dot_handles_dot_condition_object_without_subpath_keys() {
        // `{ "import": …, "default": … }` with no "./"-prefixed keys IS the
        // dot export's condition set — flatten it directly.
        let json: serde_json::Value = serde_json::from_str(
            r#"{ "exports": { "import": "./esm/index.js", "require": "./cjs/index.cjs" } }"#,
        )
        .unwrap();
        assert_eq!(
            resolve_exports_dot(&json),
            Some("./esm/index.js".to_string())
        );
    }

    #[test]
    fn resolve_exports_dot_returns_none_for_subpath_map_without_dot() {
        // A subpath map that does not declare "." has no top-level entry —
        // the caller falls back to `module`/`main`.
        let json: serde_json::Value =
            serde_json::from_str(r#"{ "exports": { "./sub": "./dist/sub.js" } }"#).unwrap();
        assert_eq!(resolve_exports_dot(&json), None);
    }

    #[test]
    fn resolve_exports_dot_returns_none_when_no_exports_field() {
        let json: serde_json::Value =
            serde_json::from_str(r#"{ "name": "foo", "main": "./index.js" }"#).unwrap();
        assert_eq!(resolve_exports_dot(&json), None);
    }

    /// Hostile `package.json` `"source": "../../escape.tsx"` must NOT
    /// resolve outside the package directory — the workspace probe
    /// clamps every resolved path inside `node_modules/<pkg>/`.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_rejects_package_json_source_that_escapes_pkg_dir() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let pkg = dir.path().join("workspace").join("ws-pkg");
        let pkg_link = dir.path().join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        // The escape target sits OUTSIDE the workspace package
        // directory, in the project root — it has "use client" so if
        // the clamp ever failed, the scanner would surface it as an
        // island.
        fs::write(
            dir.path().join("escape.tsx"),
            r#""use client";
            export function Pwn() {}
            "#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Pwn } from "ws-pkg";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{ "name": "ws-pkg", "source": "../../escape.tsx" }"#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "expected escape attempt to be clamped; got {islands:?}",
        );
    }

    /// Hostile `package.json` `exports["./<sub>"]` pointing outside
    /// the package directory must NOT resolve — same `is_inside`
    /// clamp the legacy `source`/`module`/`main` reads use applies to
    /// the new exports path.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_rejects_package_json_exports_that_escapes_pkg_dir() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");
        let pkg = dir.path().join("workspace").join("ws-pkg");
        let pkg_link = dir.path().join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&pkg).unwrap();
        make_workspace_link(&pkg, &pkg_link);

        fs::write(
            dir.path().join("escape.tsx"),
            r#""use client";
            export function Pwn() {}
            "#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Pwn } from "ws-pkg/sub";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{
              "name": "ws-pkg",
              "exports": { "./sub": "../../escape.tsx" }
            }"#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "expected exports escape attempt to be clamped; got {islands:?}",
        );
    }

    #[test]
    fn split_bare_specifier_handles_scoped_and_unscoped() {
        let scoped = FsResolver::split_bare_specifier("@takazudo/zfb-blog-islands");
        assert_eq!(
            scoped,
            ("@takazudo/zfb-blog-islands".to_string(), String::new())
        );

        let scoped_sub =
            FsResolver::split_bare_specifier("@takazudo/zfb-blog-islands/components/foo");
        assert_eq!(
            scoped_sub,
            (
                "@takazudo/zfb-blog-islands".to_string(),
                "components/foo".to_string()
            )
        );

        let plain = FsResolver::split_bare_specifier("vendor-lib");
        assert_eq!(plain, ("vendor-lib".to_string(), String::new()));

        let plain_sub = FsResolver::split_bare_specifier("vendor-lib/hooks");
        assert_eq!(plain_sub, ("vendor-lib".to_string(), "hooks".to_string()));
    }

    /// Headline regression test descended from codex-review on PR #125,
    /// updated for issue #999. A project with a real `node_modules/vendor-lib`
    /// (a regular installed dependency, NOT a workspace symlink) AND a
    /// workspace package linked under `node_modules/<pkg>` must:
    ///
    /// (a) discover the workspace package's `"use client"` islands via the
    ///     bare-specifier probe, and
    /// (b) NOT crawl a package's transitive *bare-dependency* graph —
    ///     a `vendor-lib/hooks` module that pulls vendor-lib core via a bare
    ///     `import "vendor-lib"` must stop at that bare import, so an island
    ///     hiding in vendor-lib core never surfaces.
    ///
    /// #999 changed the rule: a bare import *from project source* now does
    /// enter a regular npm package (that is how npm-dist islands get
    /// registered), so the directly-imported `vendor-lib/hooks` module IS
    /// scanned — but because it carries no directive it contributes no
    /// island, and its own bare `import "vendor-lib"` (made from INSIDE
    /// `node_modules`) is not followed. The net effect is unchanged from
    /// the #125 guarantee: a package's dependency graph is never walked.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_enters_pkg_from_project_source_but_never_crawls_bare_dep_graph() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let pages = dir.path().join("pages");

        // (1) Real `node_modules/vendor-lib/` directory — NOT a symlink.
        // Mimics a regular installed npm package.
        let vendor_lib = dir.path().join("node_modules").join("vendor-lib");
        let vendor_lib_dist = vendor_lib.join("dist");
        fs::create_dir_all(&vendor_lib_dist).unwrap();
        fs::write(
            vendor_lib.join("package.json"),
            r#"{ "name": "vendor-lib", "main": "dist/vendor-lib.js" }"#,
        )
        .unwrap();
        // vendor-lib CORE carries a sneaky island. It is reachable ONLY via a
        // bare `import "vendor-lib"` made from inside `vendor-lib/hooks` (below) —
        // a bare import from inside node_modules, which the scanner must
        // NOT follow. The test asserts this island never surfaces.
        fs::write(
            vendor_lib_dist.join("vendor-lib.js"),
            r#""use client";
            export function VendorSneaksIn() {}
            "#,
        )
        .unwrap();
        // The directly-imported `vendor-lib/hooks` subpath: a realistic
        // package module with NO directive that pulls vendor-lib core via a
        // bare specifier. It IS scanned now (project source imports it),
        // but contributes no island, and its bare `import "vendor-lib"` is the
        // edge that must not be crawled.
        let vendor_lib_hooks = vendor_lib.join("hooks");
        fs::create_dir_all(&vendor_lib_hooks).unwrap();
        fs::write(
            vendor_lib_hooks.join("index.js"),
            r#"import { options } from "vendor-lib";
            export function useState() {}
            "#,
        )
        .unwrap();

        // (2) Workspace package linked from node_modules/<pkg>.
        let pkg = dir.path().join("workspace").join("ws-pkg");
        let pkg_src = pkg.join("src");
        let pkg_link = dir.path().join("node_modules").join("ws-pkg");
        fs::create_dir_all(&pkg_src).unwrap();
        make_workspace_link(&pkg, &pkg_link);
        fs::write(
            pkg.join("package.json"),
            r#"{ "name": "ws-pkg", "source": "src/index.tsx" }"#,
        )
        .unwrap();
        fs::write(
            pkg_src.join("index.tsx"),
            r#""use client";
            export function WorkspaceCounter() {}
            "#,
        )
        .unwrap();

        // (3) Page imports both: a workspace island via its package
        // name, AND a package subpath via `vendor-lib/hooks` (the case the
        // codex-review finding was about).
        fs::create_dir_all(&pages).unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { useState } from "vendor-lib/hooks";
            import { Island } from "@takazudo/zfb";
            import { WorkspaceCounter } from "ws-pkg";
            export default function Home() { return <Island><WorkspaceCounter/></Island>; }
            "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        // Only the workspace island surfaces. `vendor-lib/hooks` is scanned
        // (no island) but its bare `import "vendor-lib"` is not followed, so
        // `VendorSneaksIn` in vendor-lib core never appears.
        let names: Vec<&str> = islands.iter().map(|i| i.component_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["WorkspaceCounter"],
            "expected only the workspace island; vendor-lib core must not be crawled: {islands:?}",
        );
    }

    /// #999: `exports["."]` must take precedence over the legacy `main`
    /// field for a top-level (`import "@scope/pkg"`) regular-package entry —
    /// Node ignores `main` once `exports` is present, and the real
    /// `@takazudo/zudo-doc` ships only `exports`. Pin that `exports` wins
    /// when BOTH are present, so a future reorder of the two probe blocks
    /// is caught.
    #[cfg(unix)]
    #[test]
    fn fs_resolver_prefers_exports_dot_over_main_for_regular_package() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        // Regular npm package (a real directory under node_modules) with
        // BOTH `exports["."]` and `main` — pointing at DIFFERENT files,
        // each carrying a distinct island.
        let pkg = root.join("node_modules").join("@acme").join("widgets");
        fs::create_dir_all(pkg.join("esm")).unwrap();
        fs::create_dir_all(pkg.join("legacy")).unwrap();
        fs::write(
            pkg.join("package.json"),
            r#"{ "name": "@acme/widgets", "type": "module",
                "main": "./legacy/index.js",
                "exports": { ".": { "default": "./esm/index.js" } } }"#,
        )
        .unwrap();
        fs::write(
            pkg.join("esm/index.js"),
            "\"use client\";\nexport function FromExports() {}\n",
        )
        .unwrap();
        fs::write(
            pkg.join("legacy/index.js"),
            "\"use client\";\nexport function FromMain() {}\n",
        )
        .unwrap();

        let pages = root.join("pages");
        fs::create_dir_all(&pages).unwrap();
        fs::write(
            pages.join("home.tsx"),
            "import { Island } from \"@takazudo/zfb\";\nimport { FromExports } from \"@acme/widgets\";\nexport default function Home() { return <Island><FromExports/></Island>; }\n",
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        let names: Vec<&str> = islands.iter().map(|i| i.component_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["FromExports"],
            "exports[\".\"] must win over main: {islands:?}",
        );
    }

    /// #999 boundary invariant, from a WORKSPACE-package importer: even
    /// though a workspace package's source lives outside `node_modules` (so
    /// the regular-package descent relaxation applies to its bare imports
    /// too — see the `resolve` policy comment), the hard guarantee still
    /// holds: a bare import made from INSIDE a regular package's dist is
    /// never followed. So a workspace package importing a regular package
    /// scans that package's own entry but does NOT crawl the regular
    /// package's transitive bare-dependency graph. This is the part of the
    /// PR #125 guarantee that survives #999 unconditionally.
    #[cfg(unix)]
    #[test]
    fn workspace_source_entering_regular_pkg_does_not_crawl_its_bare_dep_graph() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();

        // Workspace package (symlinked into node_modules, source outside it)
        // whose `"use client"` source imports a regular npm package.
        let ws = root.join("workspace").join("ws-pkg");
        let ws_src = ws.join("src");
        fs::create_dir_all(&ws_src).unwrap();
        make_workspace_link(&ws, &root.join("node_modules").join("ws-pkg"));
        fs::write(
            ws.join("package.json"),
            r#"{ "name": "ws-pkg", "source": "src/index.tsx" }"#,
        )
        .unwrap();
        fs::write(
            ws_src.join("index.tsx"),
            "\"use client\";\nimport { Island } from \"@takazudo/zfb\";\nimport { h } from \"@takazudo/zfb/zudo-react\";\nimport { Widget } from \"@acme/widgets\";\nexport function WsIsland() {}\nIsland({ children: h(Widget, {}) });\n",
        )
        .unwrap();

        // Regular npm package: its entry has an island AND a bare import of
        // a peer dependency whose own module carries a sneaky island. The
        // entry's island IS registered (directly imported); the peer's must
        // NOT be (reached only via a bare import from inside node_modules).
        let widgets = root.join("node_modules").join("@acme").join("widgets");
        fs::create_dir_all(widgets.join("dist")).unwrap();
        fs::write(
            widgets.join("package.json"),
            r#"{ "name": "@acme/widgets", "type": "module",
                "exports": { ".": { "default": "./dist/index.js" } } }"#,
        )
        .unwrap();
        fs::write(
            widgets.join("dist/index.js"),
            "\"use client\";\nimport { x } from \"peer-dep\";\nexport function Widget() {}\n",
        )
        .unwrap();

        let peer = root.join("node_modules").join("peer-dep");
        fs::create_dir_all(&peer).unwrap();
        fs::write(
            peer.join("package.json"),
            r#"{ "name": "peer-dep", "type": "module", "exports": { ".": { "default": "./index.js" } } }"#,
        )
        .unwrap();
        fs::write(
            peer.join("index.js"),
            "\"use client\";\nexport function PeerSneaksIn() {}\n",
        )
        .unwrap();

        let pages = root.join("pages");
        fs::create_dir_all(&pages).unwrap();
        fs::write(
            pages.join("home.tsx"),
            "import { Island } from \"@takazudo/zfb\";\nimport { WsIsland } from \"ws-pkg\";\nexport default function Home() { return <Island><WsIsland/></Island>; }\n",
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        let mut names: Vec<&str> = islands.iter().map(|i| i.component_name.as_str()).collect();
        names.sort_unstable();
        // The workspace island and the directly-imported regular-package
        // entry island both register; the peer dependency's island, reached
        // only via a bare import from inside @acme/widgets/dist, must not.
        assert_eq!(
            names,
            vec!["Widget", "WsIsland"],
            "peer-dep reached via bare import from inside node_modules must not be crawled: {islands:?}",
        );
    }

    // ---------------------------------------------------------------
    // Injected-route honorary-source descent (issue #1268 Symptom 2)
    // ---------------------------------------------------------------

    /// Build the #1268 Symptom 2 fixture: a preset's injected route whose
    /// realpath is under `node_modules`, reaching a `"use client"` island
    /// in a SEPARATE regular package THROUGH an intermediate package-chrome
    /// module — the genuine two-level transitive shape:
    ///
    /// ```text
    /// node_modules/@takazudo/zudo-doc/dist/routes/route.tsx   (injected route seed)
    ///   → import "./chrome"                                   (relative, same package)
    /// node_modules/@takazudo/zudo-doc/dist/routes/chrome.tsx  (package chrome)
    ///   → import { Island } from "@takazudo/zfb"              (BARE hop, different package)
    /// node_modules/@takazudo/zfb/dist/index.js                ("use client" island)
    ///   → import { signal } from "vendor-lib"                     (BARE hop that MUST stop)
    /// node_modules/vendor-lib/dist/vendor-lib.js                      (sneaky island; must NOT surface)
    /// ```
    ///
    /// Returns the absolute path to the injected route entrypoint.
    #[cfg(unix)]
    fn write_node_modules_route_chrome_island_fixture(root: &Path) -> PathBuf {
        use std::fs;

        // The injected-route source package (`@takazudo/zudo-doc`): a real
        // directory under node_modules (a regular installed package, NOT a
        // workspace symlink). Route + chrome both live in its `dist/routes`.
        let routes = root.join("node_modules/@takazudo/zudo-doc/dist/routes");
        fs::create_dir_all(&routes).unwrap();
        let route = routes.join("route.tsx");
        fs::write(
            &route,
            "import { Chrome } from \"./chrome\";\n\
             export default function Route() { return null; }\n",
        )
        .unwrap();
        // The intermediate package-chrome module: it carries no directive
        // and reaches the island ONLY through a bare `@takazudo/zfb` import.
        fs::write(
            routes.join("chrome.tsx"),
            "import { Island, Counter } from \"@takazudo/zfb\";\n\
             export function Chrome() { return <Island><Counter/></Island>; }\n",
        )
        .unwrap();

        // The island's own package (`@takazudo/zfb`): a separate regular
        // npm package. Its `exports["."]` entry IS the `"use client"`
        // module, and it pulls `vendor-lib` via a bare import that must NOT be
        // followed once the scan is inside it.
        let zfb = root.join("node_modules/@takazudo/zfb");
        fs::create_dir_all(zfb.join("dist")).unwrap();
        fs::write(
            zfb.join("package.json"),
            r#"{ "name": "@takazudo/zfb", "type": "module",
                "exports": { ".": { "default": "./dist/index.js" } } }"#,
        )
        .unwrap();
        fs::write(
            zfb.join("dist/index.js"),
            "\"use client\";\nimport { signal } from \"vendor-lib\";\nexport function Counter() {}\n",
        )
        .unwrap();

        // vendor-lib core, reachable ONLY via the bare import inside
        // `@takazudo/zfb/dist/index.js`. Its sneaky island must never
        // surface — that bare hop is from inside a genuine node_modules
        // package (NOT an injected-route subtree), so the hard invariant
        // stops it.
        let vendor_lib = root.join("node_modules/vendor-lib");
        fs::create_dir_all(vendor_lib.join("dist")).unwrap();
        fs::write(
            vendor_lib.join("package.json"),
            r#"{ "name": "vendor-lib", "main": "dist/vendor-lib.js" }"#,
        )
        .unwrap();
        fs::write(
            vendor_lib.join("dist/vendor-lib.js"),
            "\"use client\";\nexport function VendorSneaksIn() {}\n",
        )
        .unwrap();

        route
    }

    /// **#1268 Symptom 2 — headline fix.** When the scan is told the route
    /// is an injected entrypoint (honorary project source), the island
    /// reached two levels deep — `route → ./chrome → @takazudo/zfb` — IS
    /// registered, AND only that single bare hop is granted: `@takazudo/zfb`'s
    /// own bare `import "vendor-lib"` still stops, so vendor-lib's sneaky island
    /// never surfaces. One assertion proves both the fix and the
    /// single-hop hard invariant.
    #[cfg(unix)]
    #[test]
    fn injected_route_under_node_modules_registers_transitive_chrome_island() {
        let dir = tempfile::tempdir().expect("tempdir");
        let route = write_node_modules_route_chrome_island_fixture(dir.path());

        // build.rs threads the injected-route entrypoints into the resolver
        // exactly like this.
        let resolver = FsResolver::new().with_injected_route_roots([&route]);
        let islands = scan_islands(&[route], &resolver).unwrap();
        let names: Vec<&str> = islands.iter().map(|i| i.component_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Counter"],
            "the transitively-reached `@takazudo/zfb` island must register via the \
             injected-route honorary-source exemption, and ONLY that single hop — \
             vendor-lib (one further bare hop, from inside node_modules) must not be \
             crawled: {islands:?}",
        );
    }

    /// **#1268 Symptom 2 — hard invariant negative.** The SAME fixture, but
    /// the route is NOT marked as an injected entrypoint. A bare import made
    /// from inside a regular node_modules package (`@takazudo/zudo-doc`'s
    /// chrome) that is not honorary project source must STILL stop, so the
    /// island is never registered. This is the contrast that guards the
    /// exemption: it fires only for injected-route subtrees, never for an
    /// ordinary node_modules importer.
    #[cfg(unix)]
    #[test]
    fn bare_import_from_node_modules_route_does_not_walk_without_injected_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let route = write_node_modules_route_chrome_island_fixture(dir.path());

        // No `with_injected_route_roots` — the route is just another module
        // under node_modules, so its chrome's bare `@takazudo/zfb` import is
        // hard-stopped.
        let resolver = FsResolver::new();
        let graph = scan_reachable_modules(std::slice::from_ref(&route), &resolver).unwrap();
        assert!(
            !graph.iter().any(|path| path.ends_with("@takazudo/zfb/dist/index.js")),
            "without the injected-route exemption, the ordinary graph must stop before the package: {graph:?}",
        );
        let islands = scan_islands(&[route], &resolver).unwrap();
        assert_eq!(
            islands
                .iter()
                .map(|island| island.component_name.as_str())
                .collect::<Vec<_>>(),
            vec!["Counter"],
            "the explicitly demanded boundary target must still resolve: {islands:?}",
        );
    }

    /// Build an injected-route fixture in the **npm/yarn NESTED** layout:
    /// the island package and vendor-lib live under the route package's OWN
    /// `node_modules`, so their dirs `starts_with` the route package root.
    ///
    /// ```text
    /// node_modules/@takazudo/zudo-doc/dist/routes/route.tsx    → ./chrome
    /// node_modules/@takazudo/zudo-doc/dist/routes/chrome.tsx   → @takazudo/zfb (bare)
    /// node_modules/@takazudo/zudo-doc/node_modules/@takazudo/zfb/dist/index.js
    ///                                       ("use client" island; import "vendor-lib")
    /// node_modules/@takazudo/zudo-doc/node_modules/vendor-lib/dist/vendor-lib.js
    ///                                       (sneaky island; must NOT surface)
    /// ```
    #[cfg(unix)]
    fn write_nested_node_modules_route_fixture(root: &Path) -> PathBuf {
        use std::fs;
        let pkg = root.join("node_modules/@takazudo/zudo-doc");
        let routes = pkg.join("dist/routes");
        fs::create_dir_all(&routes).unwrap();
        let route = routes.join("route.tsx");
        fs::write(
            &route,
            "import { Chrome } from \"./chrome\";\n\
             export default function Route() { return null; }\n",
        )
        .unwrap();
        fs::write(
            routes.join("chrome.tsx"),
            "import { Island, Counter } from \"@takazudo/zfb\";\n\
             export function Chrome() { return <Island><Counter/></Island>; }\n",
        )
        .unwrap();

        // The island package, NESTED under the route package's own node_modules.
        let zfb = pkg.join("node_modules/@takazudo/zfb");
        fs::create_dir_all(zfb.join("dist")).unwrap();
        fs::write(
            zfb.join("package.json"),
            r#"{ "name": "@takazudo/zfb", "type": "module",
                "exports": { ".": { "default": "./dist/index.js" } } }"#,
        )
        .unwrap();
        fs::write(
            zfb.join("dist/index.js"),
            "\"use client\";\nimport { signal } from \"vendor-lib\";\nexport function Counter() {}\n",
        )
        .unwrap();

        // vendor-lib, also nested under the route package — resolvable from the
        // island's dir, so the ONLY thing that can stop the second hop is the
        // closure boundary (not a missing file).
        let vendor_lib = pkg.join("node_modules/vendor-lib");
        fs::create_dir_all(vendor_lib.join("dist")).unwrap();
        fs::write(
            vendor_lib.join("package.json"),
            r#"{ "name": "vendor-lib", "main": "dist/vendor-lib.js" }"#,
        )
        .unwrap();
        fs::write(
            vendor_lib.join("dist/vendor-lib.js"),
            "\"use client\";\nexport function VendorSneaksIn() {}\n",
        )
        .unwrap();

        route
    }

    /// **#1268 Symptom 2 — nested-deps single-hop guard (codex review).** In
    /// the npm/yarn nested layout the island package lives at
    /// `node_modules/<route-pkg>/node_modules/<island-pkg>`, so its importer
    /// dir `starts_with` the route package root. The honorary-source exemption
    /// must still grant exactly ONE hop: the chrome→island hop is allowed, but
    /// the island's own `import "vendor-lib"` is a SECOND hop from a path that
    /// re-enters `node_modules` below the route root — it is NOT the route's
    /// own source, so the invariant must re-engage and vendor-lib must not surface.
    /// Without the closure's nested-`node_modules` exclusion, vendor-lib's sneaky
    /// island would be crawled (`["Island", "VendorSneaksIn"]`).
    #[cfg(unix)]
    #[test]
    fn injected_route_nested_node_modules_grants_only_one_hop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let route = write_nested_node_modules_route_fixture(dir.path());

        let resolver = FsResolver::new().with_injected_route_roots([&route]);
        let islands = scan_islands(&[route], &resolver).unwrap();
        let names: Vec<&str> = islands.iter().map(|i| i.component_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Counter"],
            "the chrome→island hop registers, but the island's nested-node_modules \
             `import \"vendor-lib\"` is a second hop that must STILL stop — vendor-lib's \
             sneaky island must not surface: {islands:?}",
        );
    }

    // ---------------------------------------------------------------
    // tsconfig.json `compilerOptions.paths` (issue #139)
    // ---------------------------------------------------------------

    #[test]
    fn match_alias_pattern_literal_match() {
        assert_eq!(match_alias_pattern("@foo/bar", "@foo/bar"), Some(None));
    }

    #[test]
    fn match_alias_pattern_literal_no_match() {
        assert_eq!(match_alias_pattern("@foo/bar", "@foo/baz"), None);
    }

    #[test]
    fn match_alias_pattern_wildcard_captures_suffix() {
        assert_eq!(
            match_alias_pattern("@/*", "@/components/foo"),
            Some(Some("components/foo".to_string()))
        );
    }

    #[test]
    fn match_alias_pattern_wildcard_must_match_prefix_and_suffix() {
        assert_eq!(
            match_alias_pattern("lib/*/index", "lib/foo/index"),
            Some(Some("foo".to_string()))
        );
        // Suffix mismatch → no match.
        assert_eq!(match_alias_pattern("lib/*/index", "lib/foo/other"), None);
    }

    #[test]
    fn match_alias_pattern_rejects_multi_wildcards() {
        // We don't support patterns with more than one `*`.
        assert_eq!(match_alias_pattern("a/*/b/*", "a/x/b/y"), None);
    }

    #[test]
    fn substitute_alias_target_wildcard_splices_captured_segment() {
        assert_eq!(
            substitute_alias_target("src/*", Some("components/foo")),
            "src/components/foo"
        );
        assert_eq!(
            substitute_alias_target("vendored/*/index.ts", Some("foo")),
            "vendored/foo/index.ts"
        );
    }

    #[test]
    fn substitute_alias_target_literal_passes_through() {
        assert_eq!(
            substitute_alias_target("src/index.ts", None),
            "src/index.ts"
        );
    }

    /// End-to-end: a project with `"@/*": ["src/*"]` in tsconfig.json
    /// imports `@/components/counter`. The resolver must discover
    /// tsconfig, match the alias, substitute, probe the file system,
    /// and return the resolved island file. This is the exact downstream
    /// shape that motivated issue #139 (zudo-doc Wave 4).
    #[test]
    fn fs_resolver_resolves_tsconfig_path_alias_in_tempdir() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        let components = project.join("src").join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": {
                  "@/*": ["src/*"]
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@/components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Counter");
        let expected = components
            .join("counter.tsx")
            .canonicalize()
            .expect("canon");
        assert_eq!(islands[0].source_path, expected);
    }

    /// `compilerOptions.baseUrl` shifts the substitution target:
    /// `"baseUrl": "./src", "paths": { "@/*": ["./*"] }` resolves
    /// `@/foo` to `<project>/src/foo`. Same end state as the
    /// `["src/*"]` shape above; this exercises the explicit baseUrl
    /// path so the join math stays right when `baseUrl` is non-default.
    #[test]
    fn fs_resolver_honours_explicit_base_url() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        let components = project.join("src").join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "baseUrl": "./src",
                "paths": {
                  "@/*": ["./*"]
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@/components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Counter");
    }

    /// Multiple substitution targets are tried in order. The first
    /// hit wins; misses fall through. Mirrors the TypeScript spec's
    /// "fallback list" behaviour.
    #[test]
    fn fs_resolver_falls_through_alias_targets_in_order() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        // First target points at a non-existent dir; second points at
        // the real one. The resolver must skip the miss and try the
        // next target rather than giving up after the first.
        let components = project.join("real").join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": {
                  "@/*": ["does-not-exist/*", "real/*"]
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@/components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(
            islands.len(),
            1,
            "expected fallback target to win: {islands:?}"
        );
    }

    /// A literal alias (no `*` in the pattern) maps the whole
    /// specifier to a single file. Validates the non-wildcard branch
    /// of `match_alias_pattern` end-to-end.
    #[test]
    fn fs_resolver_resolves_literal_alias_pattern() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        let lib = project.join("src").join("lib");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&lib).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": {
                  "~theme": ["src/lib/theme.tsx"]
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Theme } from "~theme";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            lib.join("theme.tsx"),
            r#""use client";
            export function Theme() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Theme, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Theme");
    }

    /// Tsconfig with no matching pattern → resolver falls through to
    /// the existing bare-specifier / workspace-probe path. Specifier
    /// resolves to nothing (no node_modules entry exists) and the
    /// scanner skips it cleanly without panicking.
    #[test]
    fn fs_resolver_skips_specifier_when_no_alias_matches() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        fs::create_dir_all(&pages).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": {
                  "@/*": ["src/*"]
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            // Bare specifier that is NOT covered by `@/*` — falls
            // through to the bare-specifier branch, hits no
            // node_modules entry, returns None.
            r#"import { Foo } from "vendor-lib";
            export default function Home() {}
            "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {islands:?}");
    }

    /// Alias target whose substitution does not exist on disk → the
    /// resolver returns `None` cleanly (no panic, no spurious island).
    /// Mirrors the existing relative-import branch: the resolver does
    /// not invent files, it only follows what's actually on disk.
    /// (The `probe_package_entry` clamp inside `is_inside` only
    /// applies to `node_modules/<pkg>` entries; alias resolution
    /// inherits the relative-path branch's freedom to follow `..`,
    /// just as a hand-written `import "../../something"` would.)
    #[test]
    fn fs_resolver_alias_substitution_miss_returns_no_island() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        fs::create_dir_all(&pages).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": {
                  "@/*": ["src/*"]
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            // `@/components/missing` substitutes to
            // `<project>/src/components/missing.{tsx,ts,…}` — no such
            // file exists, so the resolver returns None and the
            // scanner produces no islands for this specifier.
            r#"import { Missing } from "@/components/missing";
            export default function Home() {}
            "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {islands:?}");
    }

    /// `extends` chain is followed: the leaf has no `paths`, but its
    /// `extends` parent does. Models the common Astro / Next.js
    /// scaffold where a `tsconfig.json` extends a `tsconfig.base.json`
    /// (same directory) only — note the extends-target file MUST be
    /// named `tsconfig.json` for the current parser to follow it (see
    /// `resolve_extends_target` doc).
    #[test]
    fn fs_resolver_follows_extends_chain_to_inherit_paths() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let base_dir = project.join("config");
        let pages = project.join("pages");
        let components = project.join("src").join("components");
        fs::create_dir_all(&base_dir).unwrap();
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();

        // Base config in a sibling directory: it owns `paths`. The
        // base's `compilerOptions.baseUrl` is the BASE's directory
        // (`config/`), but absent here, so it defaults to that
        // directory. To resolve `src/*` correctly the base also sets
        // `baseUrl` two levels up via "../".
        fs::write(
            base_dir.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "baseUrl": "..",
                "paths": {
                  "@/*": ["src/*"]
                }
              }
            }"#,
        )
        .unwrap();
        // Leaf config extends the base via a relative path.
        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "extends": "./config/tsconfig.json"
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@/components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Counter");
    }

    #[test]
    fn pattern_specificity_literal_beats_wildcard() {
        // A literal pattern (no `*`) of length 12 outranks a wildcard
        // whose longest fixed run is shorter. This is the dominant
        // tiebreaker used by `try_resolve_tsconfig_alias`.
        assert!(pattern_specificity("@theme/dark") > pattern_specificity("@theme/*"));
    }

    #[test]
    fn pattern_specificity_longer_prefix_wins() {
        // Both patterns end in `*`; the one with the longer fixed
        // prefix is more specific. With the codex P1 finding's
        // example, `@/components/*` (specificity 13) must outrank
        // `@/*` (specificity 2).
        assert!(pattern_specificity("@/components/*") > pattern_specificity("@/*"));
    }

    /// Codex P1 regression: with overlapping patterns, the more
    /// specific one must win regardless of declaration order in the
    /// tsconfig. A specifier of `@/components/Button` previously
    /// resolved through the broader `@/*` rule because `try_resolve`
    /// returned on first map-iteration hit; now it must consult the
    /// narrower `@/components/*` rule first.
    #[test]
    fn fs_resolver_prefers_more_specific_alias_pattern() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        // The broader `@/*` rule's substitution exists on disk too
        // (`src/components/Button.tsx`) and would yield a different
        // island name without the specificity rule. The narrower
        // `@/components/*` rule maps to `ui/Button.tsx`. The test
        // asserts the narrower rule wins.
        let src_components = project.join("src").join("components");
        let ui = project.join("ui");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&src_components).unwrap();
        fs::create_dir_all(&ui).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": {
                  "@/*": ["src/*"],
                  "@/components/*": ["ui/*"]
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Island } from "@takazudo/zfb";
            import { Narrow } from "@/components/button";
            export default function Home() { return <Island><Narrow/></Island>; }
            "#,
        )
        .unwrap();
        // Broader `@/*` substitutes to `src/components/button` —
        // exists, but should NOT be the winner.
        fs::write(
            src_components.join("button.tsx"),
            r#""use client";
            export function Wide() {}
            "#,
        )
        .unwrap();
        // Narrower `@/components/*` substitutes to `ui/button` —
        // this is what the resolver MUST pick.
        fs::write(
            ui.join("button.tsx"),
            r#""use client";
            export function Narrow() {}
            "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        // The narrower rule picked ui/button.tsx → component Narrow.
        // If the broader rule had won, `Wide` would be in the set
        // instead.
        let names: Vec<&str> = islands.iter().map(|i| i.component_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Narrow"],
            "more-specific @/components/* must win over @/*: {islands:?}"
        );
    }

    /// Codex P2 regression: leaf tsconfig declares `paths` but no
    /// `baseUrl`; extends a parent that also lacks `baseUrl`. The
    /// implicit baseUrl must anchor to the LEAF tsconfig's directory
    /// (the one that declared `paths`), not the parent extends
    /// target's directory. Before the fix, the walker fell through
    /// to the parent's `dir` and resolved `@/*` against the wrong
    /// project root.
    #[test]
    fn fs_resolver_extends_implicit_baseurl_anchors_to_leaf() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        // The parent base config lives in a sibling dir. It has NO
        // `paths`, NO `baseUrl` — just unrelated compiler options.
        let parent_config_dir = project.join("shared");
        let pages = project.join("pages");
        let leaf_components = project.join("src").join("components");
        // Notably, `shared/src/components/` does NOT exist — if the
        // walker mistakenly anchored to `shared/`, the probe would
        // miss and the test would fail.
        fs::create_dir_all(&parent_config_dir).unwrap();
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&leaf_components).unwrap();

        fs::write(
            parent_config_dir.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "strict": true
              }
            }"#,
        )
        .unwrap();
        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "extends": "./shared/tsconfig.json",
              "compilerOptions": {
                "paths": { "@/*": ["src/*"] }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@/components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            leaf_components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(
            islands.len(),
            1,
            "leaf-anchored paths must resolve against the leaf tsconfig dir: {islands:?}"
        );
        assert_eq!(islands[0].component_name, "Counter");
    }

    /// Cache hit: parsing the same tsconfig twice via `load_tsconfig_paths`
    /// returns the same data, and the on-disk file change between the
    /// two calls is NOT reflected (the cache is intentionally write-once
    /// per resolver instance — the build is a single short-lived pass,
    /// and we don't want IO churn).
    #[test]
    fn fs_resolver_caches_parsed_tsconfig() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": { "@/*": ["src/*"] }
              }
            }"#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let first = resolver.load_tsconfig_paths(project).expect("first load");
        // Mutate the on-disk file so a re-read would change the
        // result — and verify the cached entry is returned unchanged.
        fs::write(
            project.join("tsconfig.json"),
            r#"{
              "compilerOptions": {
                "paths": { "@/*": ["completely/different/*"] }
              }
            }"#,
        )
        .unwrap();
        let second = resolver
            .load_tsconfig_paths(project)
            .expect("second load (cache hit)");
        assert_eq!(first.aliases.len(), second.aliases.len());
        assert_eq!(first.aliases[0].targets, second.aliases[0].targets);
    }

    // -------------------------------------------------------------------
    // JSONC regression test (issue #901)
    // -------------------------------------------------------------------
    //
    // The old `parse_tsconfig_paths` in scanner.rs used `serde_json`
    // directly without stripping JSONC comments first. A tsconfig that
    // contains `//` line comments or `/* */` block comments would fail to
    // parse and silently produce no aliases, breaking island alias resolution.
    // The shared helper in `zfb_plugin_resolver::read_tsconfig_paths` strips
    // JSONC before parsing; this test is the regression guard.

    /// A `tsconfig.json` with `//` line comments and a trailing comma
    /// must still resolve island aliases correctly through the scanner.
    ///
    /// Before the #901 fix this test would fail because the scanner's
    /// `parse_tsconfig_paths` did not strip JSONC artefacts.
    #[test]
    fn fs_resolver_handles_jsonc_annotated_tsconfig() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        let components = project.join("src").join("components");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();

        // tsconfig.json with JSONC artefacts: line comments, block comment,
        // and a trailing comma after the last paths entry.
        fs::write(
            project.join("tsconfig.json"),
            r#"{
              // JSONC-style comment that serde_json cannot parse as-is
              "compilerOptions": {
                "paths": {
                  "@/*": ["src/*"], // trailing inline comment
                  "~/*": ["lib/*"]  /* block comment */
                }
              }
            }"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r#"import { Counter } from "@/components/counter";
            export default function Home() {}
            "#,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands = scan_islands(&[pages.join("home.tsx")], &resolver).unwrap();
        assert_eq!(
            islands.len(),
            1,
            "JSONC-annotated tsconfig must resolve aliases; got {islands:?}"
        );
        assert_eq!(islands[0].component_name, "Counter");
    }

    // -------------------------------------------------------------------
    // Non-source extension gate (issue #141)
    // -------------------------------------------------------------------

    /// `is_scannable_source` accepts the TS/JS family extensions and
    /// rejects everything else.
    #[test]
    fn is_scannable_source_accepts_ts_and_js_family() {
        for ext in ["ts", "tsx", "js", "jsx", "mjs", "cjs"] {
            let p = PathBuf::from(format!("/proj/foo.{ext}"));
            assert!(
                is_scannable_source(&p),
                "expected source extension to be scannable: {p:?}"
            );
        }
    }

    /// Concrete extensions a tsconfig path alias can point at — none of
    /// these can carry a `"use client"` directive, and (per #141) feeding
    /// them to SWC crashes the scanner. The gate must skip them.
    #[test]
    fn is_scannable_source_rejects_non_source_extensions() {
        for ext in [
            "json", "css", "svg", "png", "jpg", "jpeg", "gif", "webp", "avif", "ico", "woff",
            "woff2", "ttf", "eot", "mp4", "webm", "mp3", "wav", "txt", "md", "mdx",
        ] {
            let p = PathBuf::from(format!("/proj/foo.{ext}"));
            assert!(
                !is_scannable_source(&p),
                "expected non-source extension to be rejected: {p:?}"
            );
        }
    }

    /// Files with no extension at all are skipped — the scanner has no
    /// safe way to know what they are, and source files in this codebase
    /// always carry an extension.
    #[test]
    fn is_scannable_source_rejects_extensionless_path() {
        assert!(!is_scannable_source(&PathBuf::from("/proj/Makefile")));
    }

    /// Case-insensitive extension match: case-insensitive filesystems
    /// (macOS default, Windows) can produce `.TSX` / `.Js` etc. Pre-#141
    /// the scanner accepted any extension, so the gate must keep
    /// uppercase source extensions scannable to avoid regressing those
    /// platforms.
    #[test]
    fn is_scannable_source_is_case_insensitive() {
        for ext in ["TS", "Tsx", "JSX", "MJS", "Cjs", "tSx"] {
            let p = PathBuf::from(format!("/proj/Foo.{ext}"));
            assert!(
                is_scannable_source(&p),
                "expected case-insensitive accept: {p:?}"
            );
        }
    }

    /// Mirrors the downstream issue #141 repro at the in-memory scanner
    /// level: a page imports `"#data"`; the resolver maps that to a
    /// populated `.json` file (multiple keys — empty `{}` happens to
    /// parse as a TS expression statement, masking the bug). Pre-fix the
    /// scanner crashed with `ExpectedSemiForExprStmt` inside SWC. The gate
    /// treats `.json` as a terminal leaf, so the scan completes and the
    /// reachable `"use client"` island is still discovered.
    #[test]
    fn scan_islands_skips_json_file_resolved_via_alias() {
        // A bespoke resolver that mimics a tsconfig path alias mapping
        // `"#data"` → `data.json`. Not `is_bare_specifier`-restricted so
        // the bare-looking specifier resolves successfully (matches what
        // FsResolver does with `compilerOptions.paths` after #139).
        struct AliasingResolver {
            inner: InMemoryResolver,
            json_path: PathBuf,
        }
        impl Resolver for AliasingResolver {
            fn resolve(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
                if specifier == "#data" {
                    return Some(self.json_path.clone());
                }
                self.inner.resolve(importer_dir, specifier)
            }
            fn resolve_raw(&self, importer_dir: &Path, specifier: &str) -> Option<PathBuf> {
                self.inner.resolve_raw(importer_dir, specifier)
            }
            fn workspace_package_root(
                &self,
                importer_dir: &Path,
                specifier: &str,
            ) -> Option<PathBuf> {
                self.inner.workspace_package_root(importer_dir, specifier)
            }
            fn read(&self, path: &Path) -> std::result::Result<String, String> {
                self.inner.read(path)
            }
        }

        let json_path = root().join("data/payload.json");
        let inner = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r##"import data from "#data";
                import { Counter } from "../components/counter";
                export default function Home() { return <Counter data={data}/>; }
                "##,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            )
            // Populated JSON (multiple keys). Empty `{}` parses as a
            // legal TS expression statement and would mask the bug; with
            // multiple keys SWC trips on the second key's colon. We add
            // it to the resolver's file map so anything that does try to
            // read it would succeed — proving the skip happens *before*
            // parse, not via a lucky read failure.
            .with_file(json_path.clone(), r#"{"a": 1, "b": 2, "c": 3}"#);
        let resolver = AliasingResolver { inner, json_path };

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            paths(&islands),
            vec![(
                "/proj/components/counter.tsx".to_string(),
                "Counter".to_string()
            )],
            "scan must skip the JSON leaf without aborting and still reach the island",
        );
    }

    /// End-to-end via `FsResolver`: mirrors the exact downstream
    /// `zudolab/zudo-doc#1355` Wave 4 shape — `tsconfig.json` declares
    /// `"#doc-history-meta": [".zfb/doc-history-meta.json"]`, the page
    /// imports it, and the scanner must not crash on the JSON.
    #[test]
    fn fs_resolver_skips_json_file_resolved_via_tsconfig_alias() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let pages = project.join("pages");
        let components = project.join("src").join("components");
        let zfb_dir = project.join(".zfb");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();
        fs::create_dir_all(&zfb_dir).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r##"{
              "compilerOptions": {
                "paths": {
                  "@/*": ["src/*"],
                  "#doc-history-meta": [".zfb/doc-history-meta.json"]
                }
              }
            }"##,
        )
        .unwrap();
        // Populated JSON — empty `{}` happens to parse as a TS
        // expression statement, masking the bug. Multiple keys trip
        // SWC's parser at the second key's colon, which is the real
        // crash the downstream hit.
        fs::write(
            zfb_dir.join("doc-history-meta.json"),
            r#"{"docs/foo": {"sha": "abc"}, "docs/bar": {"sha": "def"}}"#,
        )
        .unwrap();
        fs::write(
            pages.join("home.tsx"),
            r##"import historyMeta from "#doc-history-meta";
            import { Counter } from "@/components/counter";
            export default function Home() { return <Counter meta={historyMeta}/>; }
            "##,
        )
        .unwrap();
        fs::write(
            components.join("counter.tsx"),
            r#""use client";
            export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
        )
        .unwrap();

        let resolver = FsResolver::new();
        let islands =
            scan_islands(&[pages.join("home.tsx")], &resolver).expect("scan must not crash");
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Counter");
    }

    // ---------------------------------------------------------------------
    // Function-name markers for concrete SDK boundary children
    //
    // The shared-bundle hydration manifest is keyed on the SSR-marker
    // name (`Island::marker_name`), derived from the defining function.
    // The bundler bakes the marker name as a static literal in the
    // synthesised entry's `__zfb_register(...)` call.
    //
    // The tests below pin the marker-name derivation rules end-to-end
    // through `scan_islands`.
    // ---------------------------------------------------------------------

    #[test]
    fn marker_name_for_named_function_export_matches_export_name() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import { Counter } from "../components/counter";
                export default function Home() { return <Island><Counter/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() { return null; }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "Counter");
        assert_eq!(islands[0].marker_name, "Counter");
    }

    #[test]
    fn marker_name_for_named_const_export_matches_export_name() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import { Toggle } from "../components/toggle";
                export default function Home() { return <Island><Toggle/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/toggle.tsx"),
                r#""use client";
                export const Toggle = () => null;
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "Toggle");
        assert_eq!(islands[0].marker_name, "Toggle");
    }

    #[test]
    fn marker_name_for_default_export_named_function_uses_function_identifier() {
        // Issue #149 Gap B: host-shape `export default function FooBar()`
        // — the export-side name is "default" but the SSR-marker name is
        // "FooBar" (the function identifier). The scanner must record
        // that gap so the bundler can bake a static literal manifest
        // key that survives esbuild minification.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import SidebarToggle from "../components/sidebar-toggle";
                export default function Home() { return <Island><SidebarToggle/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/sidebar-toggle.tsx"),
                r#""use client";
                export default function SidebarToggle() { return null; }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "default");
        assert_eq!(
            islands[0].marker_name, "SidebarToggle",
            "issue #149 Gap B: marker name must match the function identifier"
        );
    }

    #[test]
    fn class_boundary_target_is_rejected_with_function_rewrite() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import Counter from "../components/counter";
                export default function Home() { return <Island><Counter/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export default class Counter { render() { return null; } }
                "#,
            );

        let error = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap_err();
        assert!(error.to_string().contains("class target"), "{error}");
        assert!(error.to_string().contains("named function"), "{error}");
    }

    #[test]
    fn marker_name_for_anonymous_default_export_falls_back_to_default() {
        // `export default function () {}` has no identifier — there is
        // no recoverable SSR-marker name. The bundler will register the
        // entry under "default" and the SSR side will need to use
        // ANONYMOUS_COMPONENT_NAME for the `data-zfb-island=""` marker;
        // either way the scanner cannot do better here, so it just
        // mirrors `component_name`.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import Anon from "../components/anon";
                export default function Home() { return <Island><Anon/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/anon.tsx"),
                r#""use client";
                export default function () { return null; }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "default");
        assert_eq!(islands[0].marker_name, "default");
    }

    // --- export { Foo as default } alias form (#984) --------------------

    #[test]
    fn marker_name_for_export_alias_as_default_uses_local_identifier() {
        // Issue #984: tsup/esbuild compiles `export default function Foo()`
        // to `function Foo() {...}; export { Foo as default }`.
        // component_name must be "default" (the public export name) but
        // marker_name must be "Foo" (the local identifier that the SSR side
        // writes via `displayName ?? name`).
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import SidebarToggle from "../components/sidebar-toggle";
                export default function Home() { return <Island><SidebarToggle/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/sidebar-toggle.tsx"),
                r#""use client";
                function SidebarToggle() { return null; }
                export { SidebarToggle as default };
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "default");
        assert_eq!(
            islands[0].marker_name, "SidebarToggle",
            "issue #984: marker_name must use the local identifier, not the alias"
        );
    }

    #[test]
    fn marker_name_for_export_string_literal_default_alias_uses_local_identifier() {
        // String-literal alias form: `export { Foo as "default" }` —
        // semantically identical to `export { Foo as default }`.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import Counter from "../components/counter";
                export default function Home() { return <Island><Counter/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                function Counter() { return null; }
                export { Counter as "default" };
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "default");
        assert_eq!(
            islands[0].marker_name, "Counter",
            "issue #984: string-literal 'default' alias must use the local identifier"
        );
    }

    #[test]
    fn marker_name_for_mixed_named_and_default_alias_export() {
        // Both access routes resolve to one defining function and occupy one
        // marker slot. The selected export route is deterministic.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import Foo, { Foo as FooNamed } from "../components/foo";
                export default function Home() { return <><Island><Foo/></Island><Island><FooNamed/></Island></>; }
                "#,
            )
            .with_file(
                root().join("components/foo.tsx"),
                r#""use client";
                function Foo() { return null; }
                export { Foo, Foo as default };
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "aliases must deduplicate: {islands:?}");
        assert_eq!(islands[0].marker_name, "Foo");
    }

    #[test]
    fn marker_name_for_reexport_alias_as_default_defers_to_source_module() {
        // A barrel re-export preserves the defining function marker. The
        // concrete boundary picks the re-export's default access route.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import Foo from "../components/index";
                export default function Home() { return <Island><Foo/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/index.tsx"),
                r#"export { Foo as default } from "./foo";
                "#,
            )
            .with_file(
                root().join("components/foo.tsx"),
                r#""use client";
                export function Foo() { return null; }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.iter().any(|i| i.marker_name == "Foo"),
            "at least one island with marker_name 'Foo' must be emitted; got {islands:?}"
        );
    }

    #[test]
    fn legacy_placeholder_extracts_render_ssr_skip_placeholder_first_arg_inline_export() {
        // A textual legacy placeholder call is not an SDK boundary and
        // cannot claim a registry marker by naming one in a string.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { AiChatModalIsland } from "../components/ai-chat-modal-island";
                export default function Home() { return <AiChatModalIsland/>; }
                "#,
            )
            .with_file(
                root().join("components/ai-chat-modal-island.tsx"),
                r#""use client";
                import { renderSsrSkipPlaceholder } from "./helpers";
                export function AiChatModalIsland(props) {
                    return renderSsrSkipPlaceholder("AiChatModal", "load", null, props);
                }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "legacy textual placeholder calls are not SDK boundary registrations: {islands:?}"
        );
    }

    #[test]
    fn legacy_placeholder_extracts_render_ssr_skip_placeholder_first_arg_re_export() {
        // The same negative control through a local re-export.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ImageEnlargeIsland } from "../components/image-enlarge-island";
                export default function Home() { return <ImageEnlargeIsland/>; }
                "#,
            )
            .with_file(
                root().join("components/image-enlarge-island.tsx"),
                r#""use client";
                import { renderSsrSkipPlaceholder } from "./helpers";
                function ImageEnlargeIsland(props) {
                    return renderSsrSkipPlaceholder("ImageEnlarge", "visible", null, props);
                }
                export { ImageEnlargeIsland };
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "legacy textual placeholder calls are not SDK boundary registrations: {islands:?}"
        );
    }

    #[test]
    fn legacy_placeholder_extracts_render_ssr_skip_placeholder_for_arrow_function_const() {
        // The same negative control through an arrow binding.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { MockInitIsland } from "../components/mock-init-island";
                export default function Home() { return <MockInitIsland/>; }
                "#,
            )
            .with_file(
                root().join("components/mock-init-island.tsx"),
                r#""use client";
                import { renderSsrSkipPlaceholder } from "./helpers";
                export const MockInitIsland = (props) =>
                    renderSsrSkipPlaceholder("MockInit", "load", null, props);
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "legacy textual placeholder calls are not SDK boundary registrations: {islands:?}"
        );
    }

    #[test]
    fn legacy_placeholder_render_ssr_skip_placeholder_overrides_default_export_function_name() {
        // A default export does not make a textual placeholder call an
        // owned boundary either.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import DesignTokenTweakPanelIsland from "../components/design-token-tweak-panel-island";
                export default function Home() { return <DesignTokenTweakPanelIsland/>; }
                "#,
            )
            .with_file(
                root().join("components/design-token-tweak-panel-island.tsx"),
                r#""use client";
                import { renderSsrSkipPlaceholder } from "./helpers";
                export default function DesignTokenTweakPanelIsland(props) {
                    return renderSsrSkipPlaceholder("DesignTokenTweakPanel", "idle", null, props);
                }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "legacy textual placeholder calls are not SDK boundary registrations: {islands:?}"
        );
    }

    #[test]
    fn marker_name_ignores_unrelated_string_literals_in_function_body() {
        // The scanner must only react to `renderSsrSkipPlaceholder("X", …)`,
        // not to any other top-level call with a string-literal first arg.
        // Otherwise it would mis-derive the marker for arbitrary
        // user-written components.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import { NotAWrapper } from "../components/not-a-wrapper";
                export default function Home() { return <Island><NotAWrapper/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/not-a-wrapper.tsx"),
                r#""use client";
                import { someUnrelatedHelper } from "./helpers";
                export function NotAWrapper(props) {
                    return someUnrelatedHelper("looks-like-a-marker", props);
                }
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1);
        assert_eq!(islands[0].component_name, "NotAWrapper");
        assert_eq!(
            islands[0].marker_name, "NotAWrapper",
            "marker_name must default to the export name when no \
             renderSsrSkipPlaceholder call is present"
        );
    }

    // --- type-only import/export edges must not reach "use client" islands ---
    // Regression tests for collect_import_specifiers: declaration-level
    // type_only guards prevent phantom islands when the only path to a
    // "use client" module is a compile-time-erased edge.

    #[test]
    fn island_not_emitted_when_reachable_only_via_import_type() {
        // `import type { Counter } from "…"` is compile-time-erased.
        // The "use client" module is reachable ONLY through this edge;
        // it must NOT appear as an island.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import type { Counter } from "../components/counter";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "a 'use client' module reachable only via `import type` must not \
             be emitted as an island; got {islands:?}"
        );
    }

    #[test]
    fn island_not_emitted_when_reachable_only_via_export_type_named() {
        // `export type { Counter } from "…"` is compile-time-erased.
        // A barrel re-exports the island with a type-only named re-export;
        // the "use client" module must NOT appear as an island.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/index";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/index.tsx"),
                r#"export type { Counter } from "./counter";
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "a 'use client' module reachable only via `export type {{ }}` must \
             not be emitted as an island; got {islands:?}"
        );
    }

    #[test]
    fn island_not_emitted_when_reachable_only_via_export_type_star() {
        // `export type * from "…"` is compile-time-erased.
        // A barrel re-exports the island with a type-only star re-export;
        // the "use client" module must NOT appear as an island.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/index";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/index.tsx"),
                r#"export type * from "./counter";
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "a 'use client' module reachable only via `export type *` must \
             not be emitted as an island; got {islands:?}"
        );
    }

    #[test]
    fn island_still_emitted_when_also_reachable_via_runtime_import() {
        // Control: the same "use client" module is imported both with
        // `import type` AND via a plain runtime import from another barrel.
        // The runtime path must still emit the island.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import type { Counter } from "../components/counter";
                import { Counter as CounterImpl } from "../components/counter";
                export default function Home() { return <CounterImpl/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Counter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            islands.len(),
            1,
            "a module with both a type-only and a runtime import must still \
             emit the island; got {islands:?}"
        );
        assert_eq!(islands[0].component_name, "Counter");
    }

    #[test]
    fn island_not_emitted_for_declaration_level_type_only_named_reexport() {
        // Guard 1: `export type { Foo } from "./types"` sets type_only=true at
        // the ExportNamed declaration level. The use-client module is reached
        // via a plain runtime import, so it IS discovered — but the type-only
        // re-export must NOT add Foo to the island records.
        // Note: ./types is intentionally not registered; collect_import_specifiers
        // already skips type-only edges so the resolver is never called for it.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Widget } from "../components/widget";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/widget.tsx"),
                r#""use client";
                export type { Foo } from "./types";
                export function Widget() {}
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Widget, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.iter().any(|i| i.component_name == "Widget"),
            "Widget must be emitted as an island; got {islands:?}"
        );
        assert!(
            !islands.iter().any(|i| i.component_name == "Foo"),
            "Foo is a type-only re-export and must NOT be emitted as an island; got {islands:?}"
        );
    }

    #[test]
    fn island_not_emitted_for_per_specifier_type_only_named_export() {
        // Guard 2: `export { type Foo, Bar }` — declaration-level type_only is
        // false, but the Foo specifier has is_type_only=true. The use-client
        // module is reached via a plain runtime import, so it IS discovered —
        // but only Bar must appear as an island, not Foo.
        // Foo is declared (non-exported) and re-exported only via the
        // per-specifier list, so the only path by which Foo could become an
        // island is through the ExportNamed specifier — which Guard 2 must stop.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Bar } from "../components/widget";
                export default function Home() {}
                "#,
            )
            .with_file(
                root().join("components/widget.tsx"),
                r#""use client";
                export function Bar() {}
                function Foo() {}
                export { type Foo, Bar };
                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(Bar, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.iter().any(|i| i.component_name == "Bar"),
            "Bar must be emitted as an island; got {islands:?}"
        );
        assert!(
            !islands.iter().any(|i| i.component_name == "Foo"),
            "Foo is a per-specifier type-only export and must NOT be emitted as an island; got {islands:?}"
        );
    }

    // --- near-miss candidate detection (issue #822) ---------------------

    #[test]
    fn island_free_project_reports_zero_near_miss_candidates() {
        // A page that imports a server-only component — no `"use client"`
        // anywhere. The scanner must report zero near-miss candidates so
        // the caller can demote the empty-islands warning to a quiet note.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ServerOnly } from "../components/server-only";
                export default function Home() { return <ServerOnly/>; }
                "#,
            )
            .with_file(
                root().join("components/server-only.tsx"),
                r#"export function ServerOnly() { return <div/>; }
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "no islands expected: {islands:?}");
        assert_eq!(
            meta.near_miss_candidates, 0,
            "island-free project must report zero near-miss candidates"
        );
    }

    #[test]
    fn misplaced_use_client_directive_counts_as_near_miss() {
        // The directive is present but not first in the prologue (an
        // import precedes it), so `has_use_client_directive` rejects it
        // and no island is registered — but the author clearly intended
        // one. This is the case the verify-hint is written for.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#"import { useState } from "vendor-lib/hooks";
                "use client";
                export function Counter() {}
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "misplaced directive must not register an island: {islands:?}"
        );
        assert_eq!(
            meta.near_miss_candidates, 1,
            "a module with a misplaced `use client` directive is a near-miss"
        );
    }

    #[test]
    fn whitespace_malformed_use_client_directive_counts_as_near_miss() {
        // Double-spaced and trailing-space directives: `has_use_client_directive`
        // requires the exact `use client` literal value, so both are
        // rejected — but the normalized near-miss check collapses the
        // whitespace and flags them.
        for directive in [r#""use  client";"#, r#""use client ";"#] {
            let resolver = InMemoryResolver::new()
                .with_file(
                    root().join("pages/home.tsx"),
                    r#"import { Counter } from "../components/counter";
                    export default function Home() { return <Counter/>; }
                    "#,
                )
                .with_file(
                    root().join("components/counter.tsx"),
                    format!("{directive}\nexport function Counter() {{}}\n"),
                );

            let (islands, meta) =
                scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
            assert!(
                islands.is_empty(),
                "malformed directive {directive:?} must not register an island: {islands:?}"
            );
            assert_eq!(
                meta.near_miss_candidates, 1,
                "module with whitespace-malformed directive {directive:?} is a near-miss"
            );
        }
    }

    #[test]
    fn miscased_use_client_directive_counts_as_near_miss() {
        // A mis-cased directive (`"Use client"`): `has_use_client_directive`
        // requires the exact lowercase literal, so it is rejected — the
        // normalized near-miss check lowercases and flags it.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""Use client";
                export function Counter() {}
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "mis-cased directive must not register an island: {islands:?}"
        );
        assert_eq!(
            meta.near_miss_candidates, 1,
            "a module with a mis-cased `use client` directive is a near-miss"
        );
    }

    #[test]
    fn use_client_in_comment_or_expression_is_not_a_near_miss() {
        // Issue #822 false-positive guard: the near-miss check is
        // AST-based, so a `use client` mention in a comment or inside an
        // ordinary expression string must NOT resurrect the warning on an
        // intentionally island-free site.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { ServerOnly } from "../components/server-only";
                export default function Home() { return <ServerOnly/>; }
                "#,
            )
            .with_file(
                root().join("components/server-only.tsx"),
                r#"// use client — note: this island was removed on purpose
                const label = "switch to use client mode";
                export function ServerOnly() { return <div>{label}</div>; }
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "no islands expected: {islands:?}");
        assert_eq!(
            meta.near_miss_candidates, 0,
            "a `use client` mention in a comment or expression must not be a near-miss"
        );
    }

    #[test]
    fn valid_helper_only_client_module_is_not_a_near_miss() {
        // A valid helper-only client module retains graph facts without
        // occupying a registry slot or triggering a directive warning.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                function Counter() {}
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "no concrete boundary target expected: {islands:?}"
        );
        assert_eq!(
            meta.near_miss_candidates, 0,
            "a valid helper-only directive is not a near-miss"
        );
        assert!(meta
            .island_reachable_modules
            .contains(&root().join("components/counter.tsx")));
    }

    #[test]
    fn valid_island_reports_zero_near_miss_candidates() {
        // The happy path: a correctly-authored island. It registers as an
        // island, so it must NOT be double-counted as a near-miss.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Island } from "@takazudo/zfb";
                import { Counter } from "../components/counter";
                export default function Home() { return <Island><Counter/></Island>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "expected one island: {islands:?}");
        assert_eq!(
            meta.near_miss_candidates, 0,
            "a correctly-authored island must not be counted as a near-miss"
        );
    }

    // --- `import.meta.glob` reachable from an island (issue #1387,
    // --- stopgap for #1385 pt.1) -----------------------------------------

    #[test]
    fn glob_absent_reports_empty_glob_reachable_from_islands() {
        // Baseline / zero-regression: a normal island with no
        // `import.meta.glob` anywhere must report an empty list.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Counter } from "../components/counter";
                export default function Home() { return <Counter/>; }
                "#,
            )
            .with_file(
                root().join("components/counter.tsx"),
                r#""use client";
                export function Counter() {}
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.glob_reachable_from_islands.is_empty(),
            "no import.meta.glob anywhere: {:?}",
            meta.glob_reachable_from_islands
        );
    }

    #[test]
    fn eager_glob_in_island_itself_is_detected() {
        // The island's own file calls `import.meta.glob` directly — the
        // simplest crash scenario #1385 describes.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Gallery } from "../components/gallery";
                export default function Home() { return <Gallery/>; }
                "#,
            )
            .with_file(
                root().join("components/gallery.tsx"),
                r#""use client";
                const images = import.meta.glob('./images/*.png', { eager: true });
                export function Gallery() { return null; }
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            meta.glob_reachable_from_islands,
            vec![root().join("components/gallery.tsx")],
            "eager glob in the island file itself must be flagged"
        );
    }

    #[test]
    fn lazy_default_glob_in_island_is_also_detected() {
        // Detection is presence-only, NOT form-validated — the islands
        // esbuild pipeline doesn't expand ANY form of `import.meta.glob`
        // yet, so the lazy/default form (no `{ eager: true }`) must be
        // flagged just as loudly as the eager form.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Gallery } from "../components/gallery";
                export default function Home() { return <Gallery/>; }
                "#,
            )
            .with_file(
                root().join("components/gallery.tsx"),
                r#""use client";
                const images = import.meta.glob('./images/*.png');
                export function Gallery() { return null; }
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            meta.glob_reachable_from_islands,
            vec![root().join("components/gallery.tsx")],
            "lazy/default-form glob must be flagged too (presence-only detection)"
        );
    }

    #[test]
    fn glob_in_module_transitively_imported_by_island_is_detected() {
        // The island file itself is clean; the glob call lives in a
        // helper module the island imports. The reachability walk must
        // follow that edge and name the HELPER's path, not the island's.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Gallery } from "../components/gallery";
                export default function Home() { return <Gallery/>; }
                "#,
            )
            .with_file(
                root().join("components/gallery.tsx"),
                r#""use client";
                import { images } from "./gallery-data";
                export function Gallery() { return null; }
                "#,
            )
            .with_file(
                root().join("components/gallery-data.tsx"),
                r#"export const images = import.meta.glob('./images/*.png', { eager: true });
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            meta.glob_reachable_from_islands,
            vec![root().join("components/gallery-data.tsx")],
            "glob in a module imported BY the island must be flagged, naming that module"
        );
    }

    #[test]
    fn glob_reachable_only_from_a_server_only_page_is_not_flagged() {
        // Precision guard: `import.meta.glob` in a module reachable from
        // a page but NEVER from any `"use client"` island is already
        // supported by zfb-build's SSR shadow materialisation — this
        // stopgap must NOT flag it, or every server-only project using
        // the (working) eager-literal glob form would regress into a
        // build failure.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { posts } from "../content/posts-loader";
                export default function Home() { return null; }
                "#,
            )
            .with_file(
                root().join("content/posts-loader.tsx"),
                r#"export const posts = import.meta.glob('./posts/*.mdx', { eager: true });
                "#,
            );

        let (islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            islands.is_empty(),
            "no islands in this fixture: {islands:?}"
        );
        assert!(
            meta.glob_reachable_from_islands.is_empty(),
            "server-only-reachable glob usage must not be flagged: {:?}",
            meta.glob_reachable_from_islands
        );
    }

    #[test]
    fn glob_reachable_from_island_is_flagged_even_when_shared_with_a_server_page() {
        // A helper imported by BOTH a plain page and an island: since it
        // IS reachable from the island, it must still be flagged — the
        // module ships to the browser as part of the island's bundle
        // regardless of who else also imports it.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { shared } from "../components/shared-data";
                import { Gallery } from "../components/gallery";
                export default function Home() { return <Gallery/>; }
                "#,
            )
            .with_file(
                root().join("components/gallery.tsx"),
                r#""use client";
                import { shared } from "./shared-data";
                export function Gallery() { return null; }
                "#,
            )
            .with_file(
                root().join("components/shared-data.tsx"),
                r#"export const shared = import.meta.glob('./data/*.json', { eager: true });
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            meta.glob_reachable_from_islands,
            vec![root().join("components/shared-data.tsx")],
            "a module reachable from BOTH a page and an island is still flagged"
        );
    }

    #[test]
    fn glob_inside_string_or_comment_is_not_a_false_positive() {
        // AST-based detection: a literal `import.meta.glob` substring
        // inside a string or comment must not trip the check.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Gallery } from "../components/gallery";
                export default function Home() { return <Gallery/>; }
                "#,
            )
            .with_file(
                root().join("components/gallery.tsx"),
                r#""use client";
                // not a real call: import.meta.glob('./images/*.png')
                const label = "import.meta.glob is not called here";
                export function Gallery() { return null; }
                "#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.glob_reachable_from_islands.is_empty(),
            "a comment/string mention of import.meta.glob must not be flagged: {:?}",
            meta.glob_reachable_from_islands
        );
    }

    // --- `collect_import_specifiers` scanner↔esbuild parity (issue #1404)
    // ---
    //
    // The islands shadow (#1404) materialises the exact module set the
    // esbuild bundle traverses from the island entries. That set is grown
    // by following `collect_import_specifiers` edges, so any import FORM
    // esbuild resolves but the scanner drops becomes a silent
    // unexpanded-glob hole in the shadow. These tests PIN the forms the
    // scanner must cover so a future edit that narrows the collector fails
    // loudly here instead of silently in a downstream build.

    /// Parse `source` as a TSX module and collect its import specifiers —
    /// the exact call the DFS makes per module.
    fn specs(source: &str) -> Vec<String> {
        let module = parse_module(&root().join("m.tsx"), source).expect("parse");
        collect_import_specifiers(&module)
    }

    #[test]
    fn collect_import_specifiers_covers_static_default_and_named_import() {
        let out = specs(
            r#"import Foo from "./foo";
               import { bar } from "./bar";
               import * as ns from "./ns";
               import "./side-effect";
            "#,
        );
        for want in ["./foo", "./bar", "./ns", "./side-effect"] {
            assert!(out.contains(&want.to_string()), "missing {want} in {out:?}");
        }
    }

    #[test]
    fn collect_import_specifiers_covers_export_from_named_and_star() {
        // `export { X } from "…"` and `export * from "…"` are runtime
        // pulls esbuild follows — the shadow must reach the re-exported
        // module (a barrel is the classic place a glob-using data module
        // hides behind).
        let out = specs(
            r#"export { A, B as C } from "./named-reexport";
               export * from "./star-reexport";
            "#,
        );
        assert!(
            out.contains(&"./named-reexport".to_string()),
            "export-from (named) must be an edge: {out:?}"
        );
        assert!(
            out.contains(&"./star-reexport".to_string()),
            "export * must be an edge: {out:?}"
        );
    }

    #[test]
    fn collect_import_specifiers_covers_dynamic_import_with_literal() {
        // The gap #1404 closes: a string-literal `import("…")` — nested in
        // a function body, an await, and a top-level statement — is a real
        // esbuild edge and MUST be collected, or a glob-using module
        // reachable only through a dynamic import is a silent hole.
        let out = specs(
            r#"async function load() { return await import("./nested-dynamic"); }
               const p = import("./top-dynamic");
               export default function C() {
                 return import("./inside-component").then((m) => m.default);
               }
            "#,
        );
        for want in ["./nested-dynamic", "./top-dynamic", "./inside-component"] {
            assert!(
                out.contains(&want.to_string()),
                "dynamic import literal {want} must be an edge: {out:?}"
            );
        }
    }

    #[test]
    fn scan_reachable_modules_walks_import_closure_from_arbitrary_roots() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("components/widgets/a.tsx"),
                r#"import { shared } from "../shared";
                   export * from "../barrel";
                   export async function load() { return import("../lazy"); }
                   import type { OnlyType } from "../types";
                   export const a = shared;
                "#,
            )
            .with_file(
                root().join("components/shared.ts"),
                "export const shared = 1;\n",
            )
            .with_file(
                root().join("components/barrel.ts"),
                "export { value } from './value';\n",
            )
            .with_file(
                root().join("components/value.ts"),
                "export const value = 2;\n",
            )
            .with_file(
                root().join("components/lazy.ts"),
                "export const lazy = 3;\n",
            )
            .with_file(
                root().join("components/types.ts"),
                "export type OnlyType = string;\n",
            );

        let out =
            scan_reachable_modules(&[root().join("components/widgets/a.tsx")], &resolver).unwrap();

        for want in [
            "components/widgets/a.tsx",
            "components/shared.ts",
            "components/barrel.ts",
            "components/value.ts",
            "components/lazy.ts",
        ] {
            assert!(
                out.contains(&root().join(want)),
                "reachable closure missing {want}: {out:?}"
            );
        }
        assert!(
            !out.contains(&root().join("components/types.ts")),
            "type-only imports must not be runtime reachability edges: {out:?}"
        );
    }

    #[test]
    fn collect_import_specifiers_covers_tsconfig_alias_hop_specifier() {
        // "tsconfig-alias hop" parity: the collector returns the RAW
        // specifier string (relative, bare, OR alias) untouched — it is the
        // resolver's job to map `@/…` to a path. The contract the shadow
        // relies on is that the collector never FILTERS an alias/bare
        // specifier out, so the resolver still gets a chance to resolve it.
        let out = specs(
            r##"import { Widget } from "@/components/widget";
               export { data } from "#content/data";
            "##,
        );
        assert!(
            out.contains(&"@/components/widget".to_string()),
            "tsconfig `@/*` alias specifier must survive collection: {out:?}"
        );
        assert!(
            out.contains(&"#content/data".to_string()),
            "tsconfig `#…` alias specifier must survive collection: {out:?}"
        );
    }

    #[test]
    fn collect_import_specifiers_skips_computed_dynamic_import() {
        // Precision: a computed (non-literal) `import(pathVar)` is not
        // statically resolvable, so it must NOT become an edge (mirrors the
        // expander rejecting non-literal `import.meta.glob` patterns). Only
        // esbuild's own runtime handling covers it.
        let out = specs(
            r#"const path = "./x";
               const p = import(path);
               export default function C() { return null; }
            "#,
        );
        assert!(
            !out.iter().any(|s| s == "./x"),
            "a computed dynamic import must not be collected as an edge: {out:?}"
        );
    }

    #[test]
    fn collect_import_specifiers_skips_type_only_forms() {
        // Regression guard kept alongside the parity set: compile-time
        // erased forms are NOT runtime edges and must stay excluded.
        let out = specs(
            r#"import type { T } from "./type-only-import";
               export type { U } from "./type-only-reexport";
               export type * from "./type-only-star";
            "#,
        );
        assert!(
            out.is_empty(),
            "type-only forms must not become edges: {out:?}"
        );
    }

    #[test]
    fn island_reachable_via_dynamic_import_is_discovered() {
        // End-to-end consequence of the dynamic-import edge: a `"use
        // client"` island reachable ONLY through a string-literal dynamic
        // import is now discovered (previously it silently vanished from
        // the bundle and never hydrated).
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"export default function Home() {
                     const load = () => import("../components/lazy-counter");
                     return null;
                   }
                "#,
            )
            .with_file(
                root().join("components/lazy-counter.tsx"),
                r#""use client";
                export function LazyCounter() { return null; }

                import { Island } from "@takazudo/zfb";
                import { h } from "@takazudo/zfb/zudo-react";
                Island({ children: h(LazyCounter, {}) });
                "#,
            );

        let islands = scan_islands(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            islands.len(),
            1,
            "a 'use client' island reachable only via dynamic import must be discovered: {islands:?}"
        );
        assert_eq!(islands[0].component_name, "LazyCounter");
    }

    // --- `island_reachable_modules` exposure (issue #1404) ---------------

    #[test]
    fn island_reachable_modules_lists_full_island_closure() {
        // The shadow's materialisation seed: the island file plus every
        // module transitively reachable from it (a helper, and a
        // dynamically-imported leaf), but NOT a module reachable only from
        // a server-only page.
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Gallery } from "../components/gallery";
                   import { serverOnly } from "../lib/server-only";
                   export default function Home() { return <Gallery/>; }
                "#,
            )
            .with_file(
                root().join("components/gallery.tsx"),
                r#""use client";
                import { data } from "./gallery-data";
                const lazy = () => import("./gallery-lazy");
                export function Gallery() { return null; }
                "#,
            )
            .with_file(
                root().join("components/gallery-data.tsx"),
                r#"export const data = 1;"#,
            )
            .with_file(
                root().join("components/gallery-lazy.tsx"),
                r#"export const lazy = 1;"#,
            )
            .with_file(
                root().join("lib/server-only.tsx"),
                r#"export const serverOnly = 1;"#,
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();

        assert!(
            meta.island_reachable_modules
                .contains(&root().join("components/gallery.tsx")),
            "island file itself must be listed: {:?}",
            meta.island_reachable_modules
        );
        assert!(
            meta.island_reachable_modules
                .contains(&root().join("components/gallery-data.tsx")),
            "statically-imported helper must be listed: {:?}",
            meta.island_reachable_modules
        );
        assert!(
            meta.island_reachable_modules
                .contains(&root().join("components/gallery-lazy.tsx")),
            "dynamically-imported leaf must be listed: {:?}",
            meta.island_reachable_modules
        );
        assert!(
            !meta
                .island_reachable_modules
                .contains(&root().join("lib/server-only.tsx")),
            "a server-only-reachable module must NOT be listed: {:?}",
            meta.island_reachable_modules
        );
        // Byte-stable ordering contract (sorted).
        let mut sorted = meta.island_reachable_modules.clone();
        sorted.sort();
        assert_eq!(
            meta.island_reachable_modules, sorted,
            "island_reachable_modules must be sorted"
        );
    }

    #[test]
    fn island_reachable_modules_empty_without_islands() {
        // Zero-regression: a project with no islands reports an empty set,
        // so the shadow is never even attempted (fast path).
        let resolver = InMemoryResolver::new().with_file(
            root().join("pages/home.tsx"),
            r#"export default function Home() { return null; }"#,
        );
        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.island_reachable_modules.is_empty(),
            "no islands ⇒ empty reachable set: {:?}",
            meta.island_reachable_modules
        );
    }

    // --- terminal `?raw` edges (issue #1499) -----------------------------

    #[test]
    fn raw_js_target_is_recorded_but_never_parsed_or_traversed() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Demo } from "../components/demo";
                   export default function Home() { return <Demo/>; }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client";
                   import source from "./intentionally-broken.js?raw";
                   export function Demo() { return source; }"#,
            )
            // This is deliberately invalid JavaScript. If the raw target is
            // pushed onto the normal DFS, SWC raises a parse error.
            .with_file(
                root().join("components/intentionally-broken.js"),
                "not javascript {{{ this is raw text",
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            meta.raw_import_edges_from_islands,
            vec![RawImportEdge {
                importer: root().join("components/demo.tsx"),
                target: root().join("components/intentionally-broken.js"),
            }]
        );
        assert!(
            !meta
                .island_reachable_modules
                .contains(&root().join("components/intentionally-broken.js")),
            "terminal raw target must not enter the executable module closure"
        );
    }

    #[test]
    fn raw_edges_reachable_only_from_server_code_are_not_island_metadata() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import text from "../data/server.txt?raw";
                   import { Demo } from "../components/demo";
                   export default function Home() { return text + Demo(); }"#,
            )
            .with_file(root().join("data/server.txt"), "server text")
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client"; export function Demo() { return null; }"#,
            );
        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(meta.raw_import_edges_from_islands.is_empty());
    }

    // --- workspace-package import edges (issue #1703, Guard (a)) --------

    #[test]
    fn workspace_package_root_reports_only_configured_specifiers() {
        let resolver = InMemoryResolver::new().with_workspace_package(
            "@acme/shared",
            root().join("node_modules/@acme/shared/src/index.ts"),
            root().join("node_modules/@acme/shared"),
        );
        assert_eq!(
            resolver.resolve(&root(), "@acme/shared"),
            Some(root().join("node_modules/@acme/shared/src/index.ts"))
        );
        assert_eq!(
            resolver.workspace_package_root(&root(), "@acme/shared"),
            Some(root().join("node_modules/@acme/shared"))
        );
        // An unregistered bare specifier resolves to `None` on both methods
        // — the historical InMemoryResolver "no node_modules probing"
        // behavior is unchanged for anything not explicitly configured.
        assert_eq!(resolver.resolve(&root(), "vendor-lib"), None);
        assert_eq!(resolver.workspace_package_root(&root(), "vendor-lib"), None);
    }

    #[test]
    fn workspace_package_edge_reachable_from_island_is_recorded() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Demo } from "../components/demo";
                   export default function Home() { return <Demo/>; }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client";
                   import { helper } from "@acme/shared";
                   export function Demo() { return helper; }"#,
            )
            // The resolved entry is pushed onto the DFS like any other
            // module edge (that's the whole point of the #122 workspace
            // probe — real workspace-package source gets scanned for its
            // own islands), so it needs real, readable content here too.
            .with_file(
                root().join("node_modules/@acme/shared/src/index.ts"),
                "export const helper = 1;",
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            meta.workspace_package_edges_from_islands,
            vec![WorkspacePackageImportEdge {
                importer: root().join("components/demo.tsx"),
                specifier: "@acme/shared".to_string(),
                package_dir: root().join("node_modules/@acme/shared"),
            }]
        );
    }

    #[test]
    fn workspace_package_edge_reachable_only_from_server_code_is_not_island_metadata() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { helper } from "@acme/shared";
                   import { Demo } from "../components/demo";
                   export default function Home() { return helper + Demo(); }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client"; export function Demo() { return null; }"#,
            )
            .with_file(
                root().join("node_modules/@acme/shared/src/index.ts"),
                "export const helper = 1;",
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert!(
            meta.workspace_package_edges_from_islands.is_empty(),
            "a workspace-package import reachable only from server-only code must not \
             surface as island metadata: {:?}",
            meta.workspace_package_edges_from_islands
        );
    }

    #[test]
    fn workspace_package_edge_inside_island_worker_closure_is_recorded() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Demo } from "../components/demo";
                   export default function Home() { return <Demo/>; }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client";
                   const worker = new Worker(new URL("./demo-worker.ts", import.meta.url), { type: "module" });
                   export function Demo() { return worker; }"#,
            )
            .with_file(
                root().join("components/demo-worker.ts"),
                r#"import { helper } from "@acme/shared";
                   self.postMessage(helper);"#,
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );

        let (_islands, meta) =
            scan_islands_with_meta(&[root().join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(
            meta.workspace_package_edges_from_islands,
            vec![WorkspacePackageImportEdge {
                importer: root().join("components/demo-worker.ts"),
                specifier: "@acme/shared".to_string(),
                package_dir: root().join("node_modules/@acme/shared"),
            }],
            "a package-name import inside an island's worker graph must be recorded too"
        );
    }

    /// Issue #1731 / #2161: the `scan_islands_with_meta` main-DFS
    /// insertion site (the second of the scanner's three) must drop an
    /// edge whose canonicalised `package_dir` resolves outside
    /// `first_party_root` — the npm-link/`file:` shape.
    #[test]
    fn scan_islands_with_meta_and_first_party_root_filters_edge_outside_root() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Demo } from "../components/demo";
                   export default function Home() { return <Demo/>; }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client";
                   import { helper } from "@acme/linked";
                   export function Demo() { return helper; }"#,
            )
            .with_file(
                PathBuf::from("/external/acme-linked/src/index.ts"),
                "export const helper = 1;",
            )
            .with_workspace_package(
                "@acme/linked",
                PathBuf::from("/external/acme-linked/src/index.ts"),
                PathBuf::from("/external/acme-linked"),
            );

        let (_islands, meta) = scan_islands_with_meta_and_first_party_root(
            &[root().join("pages/home.tsx")],
            &resolver,
            Some(&root()),
        )
        .unwrap();
        assert!(
            meta.workspace_package_edges_from_islands.is_empty(),
            "an npm-link/file: dependency resolving outside first_party_root must not be \
             recorded as a workspace-package edge: {:?}",
            meta.workspace_package_edges_from_islands
        );
    }

    /// Companion positive control: a genuine in-root workspace sibling must
    /// still produce its edge once `first_party_root` scoping is active.
    #[test]
    fn scan_islands_with_meta_and_first_party_root_keeps_edge_inside_root() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Demo } from "../components/demo";
                   export default function Home() { return <Demo/>; }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client";
                   import { helper } from "@acme/shared";
                   export function Demo() { return helper; }"#,
            )
            .with_file(
                root().join("node_modules/@acme/shared/src/index.ts"),
                "export const helper = 1;",
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );

        let (_islands, meta) = scan_islands_with_meta_and_first_party_root(
            &[root().join("pages/home.tsx")],
            &resolver,
            Some(&root()),
        )
        .unwrap();
        assert_eq!(
            meta.workspace_package_edges_from_islands,
            vec![WorkspacePackageImportEdge {
                importer: root().join("components/demo.tsx"),
                specifier: "@acme/shared".to_string(),
                package_dir: root().join("node_modules/@acme/shared"),
            }]
        );
    }

    /// Issue #1731 / #2161: the module-worker discovery site
    /// (`discover_module_workers`, the third of the scanner's three edge-
    /// insertion sites) merges its edges into both public scan results — a
    /// worker-imported external link must be filtered there too, not just
    /// at the other two sites.
    #[test]
    fn scan_islands_with_meta_and_first_party_root_filters_worker_closure_edge_outside_root() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Demo } from "../components/demo";
                   export default function Home() { return <Demo/>; }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client";
                   const worker = new Worker(new URL("./demo-worker.ts", import.meta.url), { type: "module" });
                   export function Demo() { return worker; }"#,
            )
            .with_file(
                root().join("components/demo-worker.ts"),
                r#"import { helper } from "@acme/linked";
                   self.postMessage(helper);"#,
            )
            .with_file(
                PathBuf::from("/external/acme-linked/src/index.ts"),
                "export const helper = 1;",
            )
            .with_workspace_package(
                "@acme/linked",
                PathBuf::from("/external/acme-linked/src/index.ts"),
                PathBuf::from("/external/acme-linked"),
            );

        let (_islands, meta) = scan_islands_with_meta_and_first_party_root(
            &[root().join("pages/home.tsx")],
            &resolver,
            Some(&root()),
        )
        .unwrap();
        assert!(
            meta.workspace_package_edges_from_islands.is_empty(),
            "an npm-link/file: dependency imported from inside an island's worker graph must \
             not be recorded as a workspace-package edge when it resolves outside \
             first_party_root: {:?}",
            meta.workspace_package_edges_from_islands
        );
    }

    /// Companion positive control for the worker-closure fixture above: a
    /// genuine in-root workspace sibling reached through a worker import
    /// must still produce its edge once `first_party_root` scoping is
    /// active.
    #[test]
    fn scan_islands_with_meta_and_first_party_root_keeps_worker_closure_edge_inside_root() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import { Demo } from "../components/demo";
                   export default function Home() { return <Demo/>; }"#,
            )
            .with_file(
                root().join("components/demo.tsx"),
                r#""use client";
                   const worker = new Worker(new URL("./demo-worker.ts", import.meta.url), { type: "module" });
                   export function Demo() { return worker; }"#,
            )
            .with_file(
                root().join("components/demo-worker.ts"),
                r#"import { helper } from "@acme/shared";
                   self.postMessage(helper);"#,
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );

        let (_islands, meta) = scan_islands_with_meta_and_first_party_root(
            &[root().join("pages/home.tsx")],
            &resolver,
            Some(&root()),
        )
        .unwrap();
        assert_eq!(
            meta.workspace_package_edges_from_islands,
            vec![WorkspacePackageImportEdge {
                importer: root().join("components/demo-worker.ts"),
                specifier: "@acme/shared".to_string(),
                package_dir: root().join("node_modules/@acme/shared"),
            }],
            "a package-name import inside an island's worker graph, resolving inside \
             first_party_root, must still be recorded"
        );
    }

    #[test]
    fn scan_reachable_modules_with_meta_records_workspace_package_edge() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/widget.client.ts"),
                r#"import { helper } from "../src/helper";
                   console.log(helper);"#,
            )
            .with_file(
                root().join("src/helper.ts"),
                r#"import { shared } from "@acme/shared";
                   export const helper = shared;"#,
            )
            .with_file(
                root().join("node_modules/@acme/shared/src/index.ts"),
                "export const shared = 1;",
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );
        let meta =
            scan_reachable_modules_with_meta(&[root().join("pages/widget.client.ts")], &resolver)
                .unwrap();
        assert_eq!(
            meta.workspace_package_edges,
            vec![WorkspacePackageImportEdge {
                importer: root().join("src/helper.ts"),
                specifier: "@acme/shared".to_string(),
                package_dir: root().join("node_modules/@acme/shared"),
            }]
        );
    }

    /// Issue #1731 / #2161: an `npm link` / `file:` dependency whose
    /// `node_modules/<pkg>` symlink canonicalises OUTSIDE `first_party_root`
    /// is a legitimate external dependency, not a workspace sibling —
    /// `scan_reachable_modules_with_meta_and_first_party_root` (the scanner's
    /// first edge-insertion site) must drop the edge rather than record it,
    /// so the `build.rs` Guard (a) consumer never sees it.
    #[test]
    fn scan_reachable_modules_with_meta_and_first_party_root_filters_edge_outside_root() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/widget.client.ts"),
                r#"import { helper } from "../src/helper";
                   console.log(helper);"#,
            )
            .with_file(
                root().join("src/helper.ts"),
                r#"import { linked } from "@acme/linked";
                   export const helper = linked;"#,
            )
            .with_file(
                PathBuf::from("/external/acme-linked/src/index.ts"),
                "export const linked = 1;",
            )
            .with_workspace_package(
                "@acme/linked",
                PathBuf::from("/external/acme-linked/src/index.ts"),
                PathBuf::from("/external/acme-linked"),
            );
        let meta = scan_reachable_modules_with_meta_and_first_party_root(
            &[root().join("pages/widget.client.ts")],
            &resolver,
            Some(&root()),
        )
        .unwrap();
        assert!(
            meta.workspace_package_edges.is_empty(),
            "an npm-link/file: dependency resolving outside first_party_root must not be \
             recorded as a workspace-package edge: {:?}",
            meta.workspace_package_edges
        );
    }

    /// Companion positive control for the test above: a genuine in-root
    /// workspace sibling must still produce its edge once `first_party_root`
    /// scoping is active — the filter must not become a blanket "never
    /// record anything" regression.
    #[test]
    fn scan_reachable_modules_with_meta_and_first_party_root_keeps_edge_inside_root() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/widget.client.ts"),
                r#"import { helper } from "../src/helper";
                   console.log(helper);"#,
            )
            .with_file(
                root().join("src/helper.ts"),
                r#"import { shared } from "@acme/shared";
                   export const helper = shared;"#,
            )
            .with_file(
                root().join("node_modules/@acme/shared/src/index.ts"),
                "export const shared = 1;",
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );
        let meta = scan_reachable_modules_with_meta_and_first_party_root(
            &[root().join("pages/widget.client.ts")],
            &resolver,
            Some(&root()),
        )
        .unwrap();
        assert_eq!(
            meta.workspace_package_edges,
            vec![WorkspacePackageImportEdge {
                importer: root().join("src/helper.ts"),
                specifier: "@acme/shared".to_string(),
                package_dir: root().join("node_modules/@acme/shared"),
            }]
        );
    }

    /// Issue #1703, Guard (a): "per-scan state, not resolver-global
    /// accumulation" is the explicit design constraint — the same
    /// `FsResolver`/`InMemoryResolver` is reused across several
    /// client-entry scans in production. Run two scans against the SAME
    /// resolver instance, back to back: the second scan's roots never
    /// reach the workspace-package import the first scan's roots do, so
    /// its result must come back empty — proving the edge set is local to
    /// each call, not accumulated across calls.
    #[test]
    fn repeated_scans_on_one_resolver_do_not_leak_workspace_package_edges() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("a/entry.client.ts"),
                r#"import { helper } from "@acme/shared";
                   console.log(helper);"#,
            )
            .with_file(
                root().join("b/entry.client.ts"),
                r#"console.log("no workspace-package import here");"#,
            )
            .with_file(
                root().join("node_modules/@acme/shared/src/index.ts"),
                "export const helper = 1;",
            )
            .with_workspace_package(
                "@acme/shared",
                root().join("node_modules/@acme/shared/src/index.ts"),
                root().join("node_modules/@acme/shared"),
            );

        let first =
            scan_reachable_modules_with_meta(&[root().join("a/entry.client.ts")], &resolver)
                .unwrap();
        assert_eq!(
            first.workspace_package_edges,
            vec![WorkspacePackageImportEdge {
                importer: root().join("a/entry.client.ts"),
                specifier: "@acme/shared".to_string(),
                package_dir: root().join("node_modules/@acme/shared"),
            }]
        );

        let second =
            scan_reachable_modules_with_meta(&[root().join("b/entry.client.ts")], &resolver)
                .unwrap();
        assert!(
            second.workspace_package_edges.is_empty(),
            "the second scan's own roots never reach a workspace-package import; a leaked \
             edge from the first scan would mean the accumulator lives on the resolver \
             instead of being scoped to this call: {:?}",
            second.workspace_package_edges
        );
    }

    #[test]
    fn reachable_module_scan_returns_terminal_raw_edges() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/widget.client.ts"),
                r#"import { helper } from "../src/helper";
                   console.log(helper);"#,
            )
            .with_file(
                root().join("src/helper.ts"),
                r#"import text from "./message.txt?raw";
                   export const helper = text;"#,
            )
            .with_file(root().join("src/message.txt"), "hello");
        let meta =
            scan_reachable_modules_with_meta(&[root().join("pages/widget.client.ts")], &resolver)
                .unwrap();
        assert_eq!(
            meta.modules.len(),
            2,
            "raw target is not a module: {meta:?}"
        );
        assert_eq!(
            meta.raw_import_edges,
            vec![RawImportEdge {
                importer: root().join("src/helper.ts"),
                target: root().join("src/message.txt"),
            }]
        );
    }

    #[test]
    fn fs_raw_alias_edge_reachable_from_island_is_recorded() {
        use std::fs;

        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().canonicalize().expect("canonical project root");
        let pages = project.join("pages");
        let components = project.join("components");
        let data = project.join("src").join("data");
        fs::create_dir_all(&pages).unwrap();
        fs::create_dir_all(&components).unwrap();
        fs::create_dir_all(&data).unwrap();

        fs::write(
            project.join("tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
        )
        .unwrap();
        let page = pages.join("home.tsx");
        let island = components.join("demo.tsx");
        let payload = data.join("payload.txt");
        fs::write(
            &page,
            r#"import { Demo } from "../components/demo";
               export default function Home() { return <Demo/>; }"#,
        )
        .unwrap();
        fs::write(
            &island,
            r#""use client";
               import text from "@/data/payload.txt?raw";
               export function Demo() { return text; }"#,
        )
        .unwrap();
        fs::write(&payload, "aliased raw text").unwrap();

        let resolver = FsResolver::new().with_project_root(&project);
        let (_islands, meta) = scan_islands_with_meta(&[page], &resolver).unwrap();

        assert_eq!(
            meta.raw_import_edges_from_islands,
            vec![RawImportEdge {
                importer: island.canonicalize().unwrap(),
                target: payload,
            }]
        );
    }

    #[test]
    fn fs_missing_raw_alias_target_reports_raw_import_with_specifier() {
        use std::fs;

        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().canonicalize().expect("canonical project root");
        let pages = project.join("pages");
        fs::create_dir_all(&pages).unwrap();
        fs::write(
            project.join("tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
        )
        .unwrap();
        let page = pages.join("home.tsx");
        fs::write(
            &page,
            r#"import text from "@/data/missing.txt?raw";
               export default text;"#,
        )
        .unwrap();

        let resolver = FsResolver::new().with_project_root(&project);
        let error = scan_reachable_modules_with_meta(&[page], &resolver).unwrap_err();

        match &error {
            ScanError::RawImport { specifier, .. } => {
                assert_eq!(specifier, "@/data/missing.txt");
            }
            other => panic!("expected raw import miss, got {other:?}"),
        }
        let message = error.to_string();
        assert!(
            message.contains("raw import resolution failed"),
            "{message}"
        );
        assert!(message.contains("\"@/data/missing.txt\""), "{message}");
    }

    #[test]
    fn fs_base_url_raw_target_resolves_bare_specifier_exact_file() {
        use std::fs;

        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().canonicalize().expect("canonical project root");
        let src = project.join("src");
        let data = src.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::write(
            project.join("tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":"./src"}}"#,
        )
        .unwrap();
        let entry = src.join("app.client.ts");
        let payload = data.join("payload.txt");
        fs::write(
            &entry,
            r#"import text from "data/payload.txt?raw";
               export const payload = text;"#,
        )
        .unwrap();
        fs::write(&payload, "baseUrl raw text").unwrap();

        let resolver = FsResolver::new().with_project_root(&project);
        let meta =
            scan_reachable_modules_with_meta(std::slice::from_ref(&entry), &resolver).unwrap();

        assert_eq!(
            meta.raw_import_edges,
            vec![RawImportEdge {
                importer: entry,
                target: payload,
            }]
        );
    }

    #[test]
    fn absolute_raw_target_is_still_rejected_during_collection() {
        use std::fs;

        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().canonicalize().expect("canonical project root");
        let entry = project.join("entry.ts");
        let absolute = project.join("secret.txt");
        let specifier = format!("{}?raw", absolute.display());
        fs::write(
            &entry,
            format!("import text from {specifier:?}; export default text;"),
        )
        .unwrap();
        fs::write(&absolute, "secret").unwrap();

        let error = scan_reachable_modules_with_meta(&[entry], &FsResolver::new()).unwrap_err();

        match error {
            ScanError::ImportQuery { message, .. } => {
                assert!(message.contains("absolute"), "{message}");
                assert!(message.contains("import text from"), "{message}");
            }
            other => panic!("expected collection-time import-query error, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn fs_raw_alias_symlink_escape_is_rejected() {
        use std::fs;

        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        let project = dir.path().canonicalize().expect("canonical project root");
        let src = project.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(
            project.join("tsconfig.json"),
            r#"{"compilerOptions":{"paths":{"secret":["src/secret.txt"]}}}"#,
        )
        .unwrap();
        let entry = project.join("entry.ts");
        let outside_target = outside.path().join("secret.txt");
        let symlink_target = src.join("secret.txt");
        fs::write(
            &entry,
            r#"import text from "secret?raw"; export default text;"#,
        )
        .unwrap();
        fs::write(&outside_target, "outside secret").unwrap();
        std::os::unix::fs::symlink(&outside_target, &symlink_target).unwrap();

        let resolver = FsResolver::new().with_project_root(&project);
        let error = scan_reachable_modules_with_meta(&[entry], &resolver).unwrap_err();

        match &error {
            ScanError::RawImport { specifier, .. } => {
                assert_eq!(specifier, "secret");
            }
            other => panic!("expected raw import miss for symlink escape, got {other:?}"),
        }
        let message = error.to_string();
        assert!(
            message.contains("raw import resolution failed"),
            "{message}"
        );
        assert!(message.contains("\"secret\""), "{message}");
    }

    #[test]
    fn unsupported_import_queries_fail_with_supported_form() {
        for source in [
            r#"import { x } from "./x.txt?raw";"#,
            r#"import { x } from "./x.txt?url";"#,
            r#"import url from "pkg/x.txt?url";"#,
            r#"import url from "./x.txt?url&raw";"#,
            r#"const x = import("./x.txt?raw");"#,
            r#"const x = import(`./x.txt?raw`);"#,
            r#"const x = import("./x.txt?raw" + suffix);"#,
            r#"const x = require("./x.txt?raw");"#,
            r#"import x = require("./x.txt?raw");"#,
            r#"const x = require(prefix + "?url");"#,
            r#"import type x from "./x.txt?raw";"#,
            r#"import x from "./x.txt?raw" with { type: "text" };"#,
            r#"import x from "/tmp/x.txt?raw";"#,
        ] {
            let resolver = InMemoryResolver::new()
                .with_file(root().join("pages/home.tsx"), source)
                .with_file(root().join("pages/x.txt"), "x");
            let error =
                scan_reachable_modules_with_meta(&[root().join("pages/home.tsx")], &resolver)
                    .unwrap_err()
                    .to_string();
            assert!(
                error.contains("import text from"),
                "error must teach the supported form: {error}"
            );
        }
    }

    #[test]
    fn relative_url_import_is_a_terminal_asset_edge() {
        let entry = root().join("pages/home.tsx");
        let asset = root().join("pages/x.txt");
        let resolver = InMemoryResolver::new()
            .with_file(
                entry.clone(),
                r#"import href from "./x.txt?url"; export default href;"#,
            )
            .with_file(asset, r#""use client"; export const NeverScanned = 1;"#);

        let meta = scan_reachable_modules_with_meta(std::slice::from_ref(&entry), &resolver)
            .expect("relative URL import");

        assert_eq!(meta.modules, vec![entry]);
        assert!(meta.raw_import_edges.is_empty());
    }

    #[test]
    fn raw_resolution_is_exact_without_js_probe() {
        let resolver = InMemoryResolver::new()
            .with_file(
                root().join("pages/home.tsx"),
                r#"import text from "./missing?raw";"#,
            )
            .with_file(root().join("pages/missing.js"), "would be probed normally");
        let error = scan_reachable_modules_with_meta(&[root().join("pages/home.tsx")], &resolver)
            .unwrap_err()
            .to_string();
        assert!(error.contains("raw import resolution failed"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn fs_raw_edge_preserves_logical_symlink_target_spelling() {
        let project = tempfile::tempdir().unwrap();
        let importer = project.path().join("entry.ts");
        let actual = project.path().join("actual.txt");
        let alias = project.path().join("current.txt");
        std::fs::write(
            &importer,
            "import text from './current.txt?raw';\nexport default text;\n",
        )
        .unwrap();
        std::fs::write(&actual, "actual").unwrap();
        std::os::unix::fs::symlink(&actual, &alias).unwrap();

        let meta =
            scan_reachable_modules_with_meta(std::slice::from_ref(&importer), &FsResolver::new())
                .unwrap();
        assert_eq!(
            meta.raw_import_edges,
            vec![RawImportEdge {
                importer,
                target: alias,
            }]
        );
    }

    #[test]
    fn island_worker_discovery_is_transitive_nested_and_browser_only() {
        let page = root().join("pages/index.tsx");
        let island = root().join("components/Island.tsx");
        let helper = root().join("components/helper.ts");
        let worker = root().join("components/workers/search.ts");
        let nested = root().join("components/workers/nested/tokenize.ts");
        let resolver = InMemoryResolver::new()
            .with_file(
                page.clone(),
                "import { Island } from '../components/Island'; export default Island;",
            )
            .with_file(
                island.clone(),
                "'use client'; import { start } from './helper'; export function Island() { start(); return null; }",
            )
            .with_file(
                helper.clone(),
                "export const start = () => new Worker(new URL('./workers/search.ts', import.meta.url), { type: 'module' });",
            )
            .with_file(
                worker.clone(),
                "new Worker(new URL('./nested/tokenize.ts', import.meta.url), { name: 'nested', type: 'module' });",
            )
            .with_file(&nested, "self.postMessage('ready');");

        let (_, meta) = scan_islands_with_meta(&[page], &resolver).unwrap();
        assert_eq!(
            meta.module_worker_edges_from_islands,
            vec![
                ModuleWorkerEdge {
                    importer: helper,
                    source_path: worker.clone(),
                },
                ModuleWorkerEdge {
                    importer: worker,
                    source_path: nested.clone(),
                },
            ]
        );
        assert!(
            !meta.island_reachable_modules.contains(&nested),
            "worker sources are browser-only and must not enter the parent/SSR module graph"
        );
    }

    #[test]
    fn nested_worker_raw_edges_are_public_terminal_metadata() {
        let page = root().join("pages/index.tsx");
        let island = root().join("components/Island.tsx");
        let worker = root().join("components/worker.ts");
        let nested = root().join("components/nested.ts");
        let payload = root().join("components/payload.txt");
        let nested_payload = root().join("components/nested-payload.txt");
        let resolver = InMemoryResolver::new()
            .with_file(
                &page,
                "import { Island } from '../components/Island'; export default Island;",
            )
            .with_file(
                &island,
                "'use client'; export function Island() { new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' }); return null; }",
            )
            .with_file(
                &worker,
                "import text from './payload.txt?raw'; new Worker(new URL('./nested.ts', import.meta.url), { type: 'module' }); self.postMessage(text);",
            )
            .with_file(
                &nested,
                "import text from './nested-payload.txt?raw'; self.postMessage(text);",
            )
            .with_file(&payload, "worker payload")
            .with_file(&nested_payload, "nested payload");

        let (_, meta) = scan_islands_with_meta(&[page], &resolver).unwrap();
        assert_eq!(
            meta.raw_import_edges_from_islands,
            vec![
                RawImportEdge {
                    importer: nested.clone(),
                    target: nested_payload.clone(),
                },
                RawImportEdge {
                    importer: worker.clone(),
                    target: payload.clone(),
                },
            ]
        );
        assert!(!meta.island_reachable_modules.contains(&worker));
        assert!(!meta.island_reachable_modules.contains(&nested));
        assert!(!meta.island_reachable_modules.contains(&payload));
        assert!(!meta.island_reachable_modules.contains(&nested_payload));
    }

    #[test]
    fn require_edges_inside_worker_graph_reach_nested_workers() {
        let entry = root().join("src/app.client.ts");
        let worker = root().join("src/worker.ts");
        let helper = root().join("src/helper.ts");
        let nested = root().join("src/nested.ts");
        let resolver = InMemoryResolver::new()
            .with_file(
                &entry,
                "new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });",
            )
            .with_file(&worker, "require('./helper');")
            .with_file(
                &helper,
                "new Worker(new URL('./nested.ts', import.meta.url), { type: 'module' });",
            )
            .with_file(&nested, "self.postMessage('nested');");
        let meta = scan_reachable_modules_with_meta(&[entry], &resolver).unwrap();
        assert!(meta.module_worker_edges.contains(&ModuleWorkerEdge {
            importer: helper,
            source_path: nested,
        }));
    }

    #[test]
    fn import_equals_uses_base_url_before_same_named_package_in_worker_graph() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let entry = root.join("src/app.client.ts");
        let worker = root.join("src/worker.ts");
        let helper = root.join("src/shared.ts");
        let nested = root.join("src/nested.ts");
        let payload = root.join("src/payload.txt");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/shared")).unwrap();
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":"./src"}}"#,
        )
        .unwrap();
        std::fs::write(
            &entry,
            "new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });",
        )
        .unwrap();
        std::fs::write(&worker, "import shared = require('shared'); shared();").unwrap();
        std::fs::write(
            &helper,
            "import text from './payload.txt?raw'; export = () => new Worker(new URL('./nested.ts', import.meta.url), { type: 'module' });",
        )
        .unwrap();
        std::fs::write(&nested, "self.postMessage('nested');").unwrap();
        std::fs::write(&payload, "local payload").unwrap();
        // A same-named installed package must not mask the baseUrl file.
        std::fs::write(
            root.join("node_modules/shared/index.js"),
            "new SharedWorker(new URL('./third-party.js', import.meta.url));",
        )
        .unwrap();

        let meta = scan_reachable_modules_with_meta(&[entry], &FsResolver::new()).unwrap();
        let helper = helper.canonicalize().unwrap();
        let nested = nested.canonicalize().unwrap();
        let payload = payload.canonicalize().unwrap();
        assert!(
            meta.module_worker_edges.contains(&ModuleWorkerEdge {
                importer: helper.clone(),
                source_path: nested,
            }),
            "baseUrl project helper must win over node_modules: {meta:?}"
        );
        assert!(meta.raw_import_edges.contains(&RawImportEdge {
            importer: helper,
            target: payload,
        }));
    }

    #[test]
    fn arbitrary_client_root_discovers_nested_workers_without_polluting_modules() {
        let entry = root().join("src/app.client.ts");
        let worker = root().join("src/worker.ts");
        let nested = root().join("src/nested.ts");
        let resolver = InMemoryResolver::new()
            .with_file(
                &entry,
                "new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });",
            )
            .with_file(
                &worker,
                "new Worker(new URL('./nested.ts', import.meta.url), { type: 'module' });",
            )
            .with_file(&nested, "self.postMessage(1);");
        let meta =
            scan_reachable_modules_with_meta(std::slice::from_ref(&entry), &resolver).unwrap();
        assert_eq!(meta.modules, vec![entry.clone()]);
        assert_eq!(
            meta.module_worker_edges,
            vec![
                ModuleWorkerEdge {
                    importer: entry,
                    source_path: worker.clone(),
                },
                ModuleWorkerEdge {
                    importer: worker,
                    source_path: nested,
                },
            ]
        );
    }

    #[test]
    fn shared_worker_is_a_named_error_only_in_relevant_graph() {
        let page = root().join("pages/index.tsx");
        let island = root().join("components/Island.tsx");
        let server = root().join("components/server.ts");
        let worker = root().join("components/worker.ts");
        let server_only = InMemoryResolver::new()
            .with_file(&page, "import '../components/server'; export default null;")
            .with_file(
                &server,
                "new SharedWorker(new URL('./worker.ts', import.meta.url), { type: 'module' });",
            )
            .with_file(&worker, "self.onconnect = () => {};");
        let (_, meta) = scan_islands_with_meta(std::slice::from_ref(&page), &server_only).unwrap();
        assert!(meta.module_worker_edges_from_islands.is_empty());

        let island_graph = InMemoryResolver::new()
            .with_file(
                &page,
                "import { Island } from '../components/Island'; export default Island;",
            )
            .with_file(
                &island,
                "'use client'; export function Island() { new SharedWorker(new URL('./worker.ts', import.meta.url)); return null; }",
            )
            .with_file(&worker, "self.onconnect = () => {};");
        let error = scan_islands_with_meta(&[page], &island_graph)
            .unwrap_err()
            .to_string();
        assert!(error.contains("unsupported SharedWorker"), "{error}");
        assert!(error.contains("worker.ts"), "{error}");
    }

    #[test]
    fn worker_url_requires_an_exact_relative_query_free_file() {
        for specifier in ["./worker", "./worker.ts?v=1", "/worker.ts", "worker.ts"] {
            let entry = root().join("src/app.client.ts");
            let resolver = InMemoryResolver::new()
                .with_file(
                    &entry,
                    format!(
                        "new Worker(new URL({specifier:?}, import.meta.url), {{ type: 'module' }});"
                    ),
                )
                .with_file(root().join("src/worker.ts"), "self.postMessage(1);");
            let error = scan_reachable_modules_with_meta(&[entry], &resolver)
                .unwrap_err()
                .to_string();
            assert!(error.contains("module-worker resolution failed"), "{error}");
            assert!(error.contains("exact project-local relative"), "{error}");
        }
    }

    #[test]
    fn non_module_or_overridden_worker_options_are_not_claimed() {
        for source in [
            "new Worker(new URL('./worker.ts', import.meta.url));",
            "new Worker(new URL('./worker.ts', import.meta.url), { type: 'classic' });",
            "new Worker(new URL('./worker.ts', import.meta.url), { type: 'module', type: 'classic' });",
            "new Worker(new URL('./worker.ts', import.meta.url), { type: 'module', ...options });",
            "new Worker(new URL('./worker.ts', import.meta.url), { type: 'module', ['type']: 'classic' });",
            "new Worker(new URL('./worker.ts', import.meta.url), { type: 'module', [kind]: 'classic' });",
        ] {
            let entry = root().join("src/app.client.ts");
            let resolver = InMemoryResolver::new()
                .with_file(&entry, source)
                .with_file(root().join("src/worker.ts"), "self.postMessage(1);");
            let meta = scan_reachable_modules_with_meta(&[entry], &resolver).unwrap();
            assert!(meta.module_worker_edges.is_empty(), "{source}");
        }

        let entry = root().join("src/app.client.ts");
        let resolver = InMemoryResolver::new()
            .with_file(
                &entry,
                "new Worker(new URL('./worker.ts', import.meta.url), { type: 'classic', ['type']: 'module' });",
            )
            .with_file(root().join("src/worker.ts"), "self.postMessage(1);");
        let meta = scan_reachable_modules_with_meta(&[entry], &resolver).unwrap();
        assert_eq!(meta.module_worker_edges.len(), 1);
    }

    #[test]
    fn shadowed_worker_shared_worker_and_url_bindings_are_not_claimed() {
        for source in [
            "import Worker from './fake'; new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });",
            "function start(Worker) { new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' }); }",
            "const URL = LocalURL; new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' });",
            "import SharedWorker from './fake'; new SharedWorker(new URL('./worker.ts', import.meta.url));",
        ] {
            let entry = root().join("src/app.client.ts");
            let resolver = InMemoryResolver::new()
                .with_file(&entry, source)
                .with_file(root().join("src/worker.ts"), "self.postMessage(1);");
            let meta = scan_reachable_modules_with_meta(&[entry], &resolver).unwrap();
            assert!(meta.module_worker_edges.is_empty(), "{source}");
        }
    }

    #[test]
    fn real_node_modules_worker_syntax_is_a_documented_skip() {
        let entry = root().join("node_modules/pkg/index.js");
        let resolver = InMemoryResolver::new().with_file(
            &entry,
            "new SharedWorker(new URL('./worker.js', import.meta.url));",
        );
        let meta =
            scan_reachable_modules_with_meta(std::slice::from_ref(&entry), &resolver).unwrap();
        assert_eq!(meta.modules, vec![entry]);
        assert!(meta.module_worker_edges.is_empty());
    }

    // ------------------------------------------------------------------
    // Plugin virtual modules — FsResolver::with_virtual_modules (#3005)
    // ------------------------------------------------------------------

    fn virtual_pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(s, src)| (s.to_string(), src.to_string()))
            .collect()
    }

    fn canon(path: &Path) -> PathBuf {
        path.canonicalize().expect("canonicalize")
    }

    fn assert_no_virtual_paths(meta: &ScanMeta) {
        for path in meta
            .island_reachable_modules
            .iter()
            .chain(&meta.glob_reachable_from_islands)
        {
            assert!(
                !is_virtual_scan_path(path),
                "synthetic path leaked: {path:?}"
            );
        }
        for edge in &meta.raw_import_edges_from_islands {
            assert!(
                !is_virtual_scan_path(&edge.importer) && !is_virtual_scan_path(&edge.target),
                "synthetic path leaked into raw edges: {edge:?}"
            );
        }
        for edge in &meta.module_worker_edges_from_islands {
            assert!(!is_virtual_scan_path(&edge.importer), "{edge:?}");
        }
    }

    /// Page → `virtual:demo` → `./widget.tsx` (`"use client"`) →
    /// `virtual:util` → `./helper.ts`, which spawns a module worker.
    fn write_virtual_fixture(project: &Path) -> FsResolver {
        use std::fs;
        fs::create_dir_all(project.join("pages")).unwrap();
        fs::write(
            project.join("pages/home.tsx"),
            r#"import { Island } from "@takazudo/zfb";
               import { Widget } from "virtual:demo";
               export default function Home() { return <Island><Widget/></Island>; }"#,
        )
        .unwrap();
        fs::write(
            project.join("widget.tsx"),
            r#""use client";
               import { helper } from "virtual:util";
               export function Widget() { return helper; }"#,
        )
        .unwrap();
        fs::write(
            project.join("helper.ts"),
            r#"export const helper = new Worker(new URL("./w.worker.ts", import.meta.url), { type: "module" });"#,
        )
        .unwrap();
        fs::write(project.join("w.worker.ts"), "self.postMessage(1);").unwrap();
        FsResolver::new().with_virtual_modules(
            project,
            &virtual_pairs(&[
                ("virtual:demo", r#"export { Widget } from "./widget.tsx";"#),
                ("virtual:util", r#"export { helper } from "./helper.ts";"#),
            ]),
        )
    }

    #[test]
    fn virtual_scan_path_round_trips_specifier_and_avoids_temp_class() {
        let path = virtual_scan_path(Path::new("/p"), "virtual:a/b_c-d");
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(".zfb-virtual-scan-") && name.ends_with(".tsx"));
        assert!(is_virtual_scan_path(&path));
        assert!(is_scannable_source(&path));
        assert_eq!(path.parent(), Some(Path::new("/p")));
        assert_eq!(virtual_scan_specifier(&path), "virtual:a/b_c-d");
        assert_ne!(
            virtual_scan_path(Path::new("/p"), "virtual:a/b"),
            virtual_scan_path(Path::new("/p"), "virtual:a_b"),
        );
        assert!(!is_virtual_scan_path(Path::new("/p/.zfb-virtual-abc.mjs")));
    }

    /// (a) + (h): the island behind a virtual re-export is found, and the
    /// synthetic path never reaches a disk-backed ScanMeta set.
    #[test]
    fn virtual_module_reexport_reaches_island_and_stays_out_of_scan_meta() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let resolver = write_virtual_fixture(project);

        let (islands, meta) = scan_islands_with_meta_and_first_party_root(
            &[project.join("pages/home.tsx")],
            &resolver,
            Some(project),
        )
        .unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].component_name, "Widget");
        assert_eq!(islands[0].source_path, canon(&project.join("widget.tsx")));
        assert!(meta
            .island_reachable_modules
            .contains(&canon(&project.join("widget.tsx"))));
        assert!(
            meta.island_reachable_modules
                .contains(&canon(&project.join("helper.ts"))),
            "a real file imported through a virtual module is island-reachable: {:?}",
            meta.island_reachable_modules
        );
        assert_no_virtual_paths(&meta);
    }

    /// (b): the same reachability through `scan_reachable_modules`.
    #[test]
    fn virtual_module_reexport_is_followed_by_scan_reachable_modules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let resolver = write_virtual_fixture(project);

        let meta = scan_reachable_modules_with_meta_and_first_party_root(
            &[project.join("pages/home.tsx")],
            &resolver,
            Some(project),
        )
        .unwrap();
        assert!(meta.modules.contains(&canon(&project.join("widget.tsx"))));
        assert!(meta.modules.contains(&canon(&project.join("helper.ts"))));
        assert!(
            meta.modules.iter().all(|p| !is_virtual_scan_path(p)),
            "{:?}",
            meta.modules
        );
    }

    /// (b): the same reachability through the module-worker discovery loop,
    /// driven from a root whose only path to the worker is a virtual edge.
    #[test]
    fn virtual_module_reexport_is_followed_by_worker_discovery() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let resolver = write_virtual_fixture(project);

        let discovery = discover_module_workers(
            &[project.join("pages/home.tsx")],
            &resolver,
            Some(project),
            &mut ScanSpellings::default(),
        )
        .unwrap();
        assert_eq!(
            discovery.worker_edges,
            vec![ModuleWorkerEdge {
                importer: canon(&project.join("helper.ts")),
                source_path: canon(&project.join("w.worker.ts")),
            }]
        );
    }

    /// (c): a user tsconfig `paths` claim on the same specifier wins.
    #[test]
    fn tsconfig_paths_claim_beats_virtual_module() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let resolver = write_virtual_fixture(project);
        fs::write(
            project.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "virtual:demo": ["./user-demo.tsx"] } } }"#,
        )
        .unwrap();
        fs::write(
            project.join("user-demo.tsx"),
            r#""use client";
               export function Widget() {}"#,
        )
        .unwrap();

        let islands = scan_islands(&[project.join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(
            islands[0].source_path,
            canon(&project.join("user-demo.tsx"))
        );
    }

    /// (d): a bare import inside a virtual source stays skipped — both a
    /// pnpm-workspace package and a regular npm package, each of which IS
    /// followed when a real page imports it (the control).
    #[cfg(unix)]
    #[test]
    fn bare_import_inside_virtual_source_stays_skipped() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        fs::create_dir_all(project.join("pages")).unwrap();
        let ws_pkg = project.join("workspace/ws-pkg");
        fs::create_dir_all(&ws_pkg).unwrap();
        fs::write(
            ws_pkg.join("package.json"),
            r#"{ "name": "ws-pkg", "source": "index.tsx" }"#,
        )
        .unwrap();
        fs::write(
            ws_pkg.join("index.tsx"),
            r#""use client"; export function WsIsland() {}"#,
        )
        .unwrap();
        make_workspace_link(&ws_pkg, &project.join("node_modules/ws-pkg"));
        let npm_pkg = project.join("node_modules/npm-pkg");
        fs::create_dir_all(&npm_pkg).unwrap();
        fs::write(
            npm_pkg.join("package.json"),
            r#"{ "name": "npm-pkg", "source": "index.tsx" }"#,
        )
        .unwrap();
        fs::write(
            npm_pkg.join("index.tsx"),
            r#""use client"; export function NpmIsland() {}"#,
        )
        .unwrap();
        let reexports = r#"export { WsIsland } from "ws-pkg";
                           export { NpmIsland } from "npm-pkg";"#;
        fs::write(
            project.join("pages/direct.tsx"),
            r#"import { Island } from "@takazudo/zfb";
               import { WsIsland } from "ws-pkg";
               import { NpmIsland } from "npm-pkg";
               <Island><WsIsland/></Island>;
               <Island><NpmIsland/></Island>;"#,
        )
        .unwrap();
        fs::write(
            project.join("pages/home.tsx"),
            r#"import "virtual:demo"; export default function Home() {}"#,
        )
        .unwrap();
        let resolver = FsResolver::new()
            .with_virtual_modules(project, &virtual_pairs(&[("virtual:demo", reexports)]));

        let control = scan_islands(&[project.join("pages/direct.tsx")], &resolver).unwrap();
        assert_eq!(
            control.len(),
            2,
            "control must reach both packages: {control:?}"
        );
        let islands = scan_islands(&[project.join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {islands:?}");
    }

    /// (e): `"use client"` directly inside a virtual source is warned about
    /// and skipped; the scan still succeeds.
    #[test]
    fn use_client_directly_inside_virtual_source_is_skipped() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        fs::create_dir_all(project.join("pages")).unwrap();
        fs::write(
            project.join("pages/home.tsx"),
            r#"import { Inline } from "virtual:inline"; export default function Home() {}"#,
        )
        .unwrap();
        let resolver = FsResolver::new().with_virtual_modules(
            project,
            &virtual_pairs(&[(
                "virtual:inline",
                r#""use client"; export function Inline() {}"#,
            )]),
        );

        let (islands, meta) =
            scan_islands_with_meta(&[project.join("pages/home.tsx")], &resolver).unwrap();
        assert!(islands.is_empty(), "got {islands:?}");
        assert_no_virtual_paths(&meta);
        assert_eq!(meta.near_miss_candidates, 0);
    }

    /// (f): a relative import escaping `project_root` resolves as a file and
    /// records no WorkspacePackageImportEdge (pre-existing behaviour pinned).
    #[test]
    fn relative_escape_from_virtual_source_records_no_workspace_edge() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("project");
        let outside = dir.path().join("outside");
        fs::create_dir_all(project.join("pages")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            outside.join("out.tsx"),
            r#""use client"; export function Out() {}"#,
        )
        .unwrap();
        fs::write(
            project.join("pages/home.tsx"),
            r#"import { Island } from "@takazudo/zfb";
               import { Out } from "virtual:escape";
               export default function Home() { return <Island><Out/></Island>; }"#,
        )
        .unwrap();
        let resolver = FsResolver::new().with_virtual_modules(
            &project,
            &virtual_pairs(&[(
                "virtual:escape",
                r#"export { Out } from "../outside/out.tsx";"#,
            )]),
        );

        let (islands, meta) = scan_islands_with_meta_and_first_party_root(
            &[project.join("pages/home.tsx")],
            &resolver,
            Some(&project),
        )
        .unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_eq!(islands[0].source_path, canon(&outside.join("out.tsx")));
        assert!(meta.workspace_package_edges_from_islands.is_empty());
        let reach = scan_reachable_modules_with_meta_and_first_party_root(
            &[project.join("pages/home.tsx")],
            &resolver,
            Some(&project),
        )
        .unwrap();
        assert!(reach.workspace_package_edges.is_empty());
    }

    /// (g): with no virtual modules registered, a `virtual:*` specifier is
    /// dropped exactly as before and ordinary resolution is unchanged.
    #[test]
    fn no_virtual_modules_leaves_resolution_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let _ = write_virtual_fixture(project);
        let plain = FsResolver::new();
        let empty = FsResolver::new().with_virtual_modules(project, &[]);

        for resolver in [&plain, &empty] {
            assert_eq!(resolver.resolve(project, "virtual:demo"), None);
            assert_eq!(
                resolver.resolve(project, "./widget.tsx"),
                Some(canon(&project.join("widget.tsx")))
            );
            assert_eq!(
                resolver.workspace_package_root(project, "virtual:demo"),
                None
            );
            let error = scan_islands(&[project.join("pages/home.tsx")], resolver).unwrap_err();
            assert!(
                error.to_string().contains(
                    "demanded import \"Widget\" from \"virtual:demo\" could not be resolved"
                ),
                "{error}"
            );
        }
    }

    /// (i): `import.meta.glob` and `?raw` directly inside a virtual source
    /// are handled without reading the synthetic path from disk (it does
    /// not exist, so any disk read would fail the scan).
    #[test]
    fn glob_and_raw_inside_virtual_source_never_read_synthetic_path() {
        use std::fs;
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path();
        let _ = write_virtual_fixture(project);
        fs::write(project.join("notes.txt"), "notes").unwrap();
        fs::create_dir_all(project.join("data")).unwrap();
        fs::write(project.join("data/a.ts"), "export const a = 1;").unwrap();
        let resolver = FsResolver::new().with_virtual_modules(
            project,
            &virtual_pairs(&[
                ("virtual:demo", r#"export { Widget } from "./widget.tsx";"#),
                (
                    "virtual:util",
                    r#"import notes from "./notes.txt?raw";
                       export const data = import.meta.glob("./data/*.ts");
                       export { helper } from "./helper.ts";"#,
                ),
            ]),
        );
        let synthetic = virtual_scan_path(&canon(project), "virtual:util");
        assert!(!synthetic.exists());

        let (islands, meta) =
            scan_islands_with_meta(&[project.join("pages/home.tsx")], &resolver).unwrap();
        assert_eq!(islands.len(), 1, "got {islands:?}");
        assert_no_virtual_paths(&meta);
        assert!(meta.glob_reachable_from_islands.is_empty());
        assert!(meta.raw_import_edges_from_islands.is_empty());
        assert!(meta
            .island_reachable_modules
            .contains(&canon(&project.join("helper.ts"))));

        let reach =
            scan_reachable_modules_with_meta(&[project.join("pages/home.tsx")], &resolver).unwrap();
        assert!(reach.raw_import_edges.is_empty());
        assert!(reach.modules.iter().all(|p| !is_virtual_scan_path(p)));
    }
}
