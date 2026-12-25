//! [`ClientBundler`] trait and shared types.
//!
//! The production implementation is [`crate::IslandsBundler`], which runs
//! typed jobs on zfb's in-process native bundler. The trait below
//! is the seam between scanning ([`crate::scanner`]) and bundling: anything
//! handed an islands set and a [`BundleConfig`] can produce a
//! `dist/assets/islands-{hash}.js` asset.
//!
//! ## Why a trait?
//!
//! The trait keeps bundling swappable without touching the scanner or the
//! render orchestrator. See [`crate::future_rust_native`] for the
//! placeholder bundler that documents the swap path.
//!
//! ## Contract
//!
//! - The bundler MUST be deterministic: the same `(islands, config)` pair
//!   must produce the same asset bytes and module-id list. Downstream
//!   hashing in [`zfb_build::pipeline::prod::ProductionAssetPipeline`]
//!   assumes byte-stable bundle output.
//! - The bundler returns the entry JS **in memory** via
//!   [`BundleOutput::bytes`] — it does NOT write `islands.js` to disk.
//!   Downstream consumers own all disk writes: the prod pipeline
//!   content-hashes and writes `islands-<hash>.js`; the dev server
//!   explicitly writes the stable `islands.js` for `ServeDir` to serve.
//!   This eliminates the duplicate `islands.js` + `islands-<hash>.js`
//!   pair that production builds previously emitted (zudolab/zzmod#497).
//! - `module_ids` returns the bundled module identifiers (typically the
//!   `component_name` of each entry; bundlers MAY widen the list to also
//!   include shared chunks). Order MUST be stable across runs.
//! - The input contains only boundary targets validated by the scanner.
//!   Helpers and other client-module exports are not registration entries;
//!   ordinary imports from selected targets still determine the bundled code.
//!   The SSR allowlist and this browser registry must derive from the same
//!   validated marker set.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use zfb_types::{DIST_ASSETS_DIR, STABLE_ISLANDS_FILENAME, STABLE_ISLANDS_URL};

/// Stable identifier of a bundled module emitted by [`ClientBundler::bundle`].
///
/// Today this is just the component name; reserved as a type alias so future
/// bundlers can carry richer info (chunk index, original specifier, …)
/// without breaking call sites.
pub type ModuleId = String;

/// One concrete function selected by a reachable SDK island boundary.
///
/// The scanner resolves aliases and re-exports to a defining binding before
/// constructing this importable route. It deduplicates the canonical
/// definition first and rejects different functions with the same public
/// marker before the flat browser registry is emitted. The public struct's
/// equality remains `(source_path, component_name)` for compatibility; it is
/// not the scanner's internal definition-identity check.
#[derive(Debug, Clone)]
pub struct Island {
    /// Exported component name from the source file. For default exports
    /// this is the literal string `"default"`.
    pub component_name: String,
    /// Path to the .tsx/.ts/.jsx/.js source that carried the
    /// `"use client"` directive. Whatever form the scanner returned —
    /// typically the resolver's resolved-path representation.
    pub source_path: PathBuf,
    /// Public marker — the actual function name the SSR side writes into the
    /// `data-zfb-island` / `data-zfb-island-skip-ssr` attribute for this
    /// island. The hydration manifest in the production shared bundle is
    /// keyed on this name (NOT [`component_name`]), because the SSR side
    /// derives the marker from `child.type.name`; a `displayName` is accepted
    /// only when it equals that function name. The browser bundler keeps names
    /// through production minification and checks the selected export against
    /// this marker.
    ///
    /// Resolution rules in the scanner (issues #149, #984):
    ///
    /// - `export default function Foo()` → `marker_name = "Foo"`.
    /// - `export { Foo as default }` / `export { Foo as "default" }` keeps
    ///   the defining function's actual name; the export spelling does not
    ///   rename it. This is also the alias form tsup/esbuild emits for named
    ///   default functions.
    /// - `export function Foo()` /
    ///   `export const Foo = ...` → `marker_name = "Foo"`.
    /// - A named function expression keeps its inner name; an anonymous
    ///   function assigned to an immutable `const` uses the inferred binding
    ///   name. An anonymous literal default function uses `"default"`.
    /// - Export and import aliases do not rename the function. Opaque default
    ///   factories and unnamed functions are unsupported.
    pub marker_name: String,
}

impl Island {
    /// Construct a new island. `marker_name` defaults to `component_name`.
    ///
    /// No path canonicalisation is done here; callers building islands by
    /// hand should pass the same path representation that the bundler's
    /// resolver expects so dedup keys line up with the rest of the
    /// pipeline.
    pub fn new(component_name: impl Into<String>, source_path: impl Into<PathBuf>) -> Self {
        let component_name = component_name.into();
        Self {
            marker_name: component_name.clone(),
            component_name,
            source_path: source_path.into(),
        }
    }

    /// Construct a new island with an explicit `marker_name` distinct
    /// from `component_name`. Use this when the scanner determines the
    /// SSR-marker name differs from the export-side name (default
    /// exports of named functions, SSR-skip wrappers, etc.).
    pub fn with_marker_name(
        component_name: impl Into<String>,
        source_path: impl Into<PathBuf>,
        marker_name: impl Into<String>,
    ) -> Self {
        Self {
            component_name: component_name.into(),
            source_path: source_path.into(),
            marker_name: marker_name.into(),
        }
    }
}

// Manually-implemented equality / hashing contract:
//
// Two islands are equal iff their `(source_path, component_name)` pair is
// equal. `marker_name` is derived metadata — including it would mean a
// scanner upgrade that refines the marker derivation (e.g. detecting a
// new helper) would silently change the dedup behaviour for the same
// source file. Excluding it keeps the contract stable across scanner
// upgrades and matches the historical (`derive(PartialEq)`) shape from
// before issue #149.
impl PartialEq for Island {
    fn eq(&self, other: &Self) -> bool {
        self.component_name == other.component_name && self.source_path == other.source_path
    }
}

impl Eq for Island {}

impl std::hash::Hash for Island {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.component_name.hash(state);
        self.source_path.hash(state);
    }
}

/// `import.meta.env.{PROD,DEV}` / `process.env.NODE_ENV` substitution mode.
///
/// This is deliberately independent of [`BundleConfig::minify`]: development
/// builds may opt into minification without becoming production builds, and
/// production builds may disable minification for diagnostics without seeing
/// development globals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BundleMode {
    /// Production build: `PROD=true`, `DEV=false`, `NODE_ENV="production"`.
    Production,
    /// Development build: `PROD=false`, `DEV=true`, `NODE_ENV="development"`.
    #[default]
    Development,
}

impl BundleMode {
    /// Whether this mode represents a production build.
    #[must_use]
    pub const fn is_prod(self) -> bool {
        matches!(self, Self::Production)
    }
}

/// Bundle configuration handed to [`ClientBundler::bundle`].
#[derive(Debug, Clone)]
pub struct BundleConfig {
    /// Identity shared with the owned server entry before either bundle is emitted.
    /// Required for a nonempty owned islands bundle; zfb produces a 16-character
    /// lowercase hex digest and the public bundler rejects missing or invalid values.
    pub zudo_react_build: Option<String>,
    /// Production / development mode for compile-time environment defines.
    pub mode: BundleMode,

    /// Minify the output. Production: `true`. Dev: `false`.
    pub minify: bool,

    /// Emit a linked sourcemap alongside the asset.
    /// Production: `false`. Dev: `true`.
    pub sourcemap: bool,

    /// Output root. The asset lands at the stable path
    /// `{outdir}/assets/islands.js`. (Hashing is the
    /// `ProductionAssetPipeline`'s job — see crate-level contract.)
    /// Default: `dist/`.
    pub outdir: PathBuf,

    /// Public base URL prefix used by [`bundle_link_href`].
    /// Default: `"/"`.
    pub base_url: String,

    /// When `true`, the islands bundler injects a side-effect
    /// `import "@takazudo/zfb-runtime/client-router";` into the synthetic
    /// shared-bundle entry so the `<ClientRouter />` View Transitions
    /// runtime (`init()`) ships in `assets/islands.js` with no
    /// `"use client"` boilerplate on the consumer's side (issue #289).
    ///
    /// The build command sets this from the islands scanner's
    /// [`crate::ScanMeta::uses_client_router`].
    ///
    /// Default `false` — when unset the generated entry source is
    /// byte-identical to a pre-#289 build, so a project not using
    /// `<ClientRouter />` sees zero new bytes in its islands bundle.
    pub client_router: bool,

    /// Stable, non-absolute labels used only in the generated registration
    /// diagnostics. Keys are the bundled `Island::source_path`s, which may
    /// point into an islands shadow; import specifiers continue to use those
    /// physical paths so the native bundler can resolve them.
    pub module_labels: BTreeMap<PathBuf, String>,

    /// When `true`, the native request enables `preserve_symlinks` so it
    /// keeps every importer anchored at its on-disk location instead of
    /// canonicalising symlinks back to their real target (issue #1404).
    ///
    /// This is the load-bearing flag for the islands shadow's symlink mode:
    /// that shadow symlinks plain source files and writes REAL expanded
    /// copies of `import.meta.glob`-using files. Without
    /// symlink preservation, the native bundler would resolve a symlinked island file
    /// to its real project path and then resolve THAT file's relative imports
    /// against the real tree — skipping the in-shadow expanded glob copy
    /// entirely and shipping the raw `import.meta.glob(` call to the browser
    /// again. With the flag, the native bundler stays at `<shadow>/…` so the expanded
    /// copies win.
    ///
    /// Some islands shadows use copy-mode instead: project-local source files
    /// are real copied files, so the expanded copies remain visible without
    /// this flag. That mirrors the SSR bundler's fallback for project
    /// `node_modules` plus tsconfig `paths`, where preserving symlinks can
    /// pin workspace-package importers under `<shadow>/node_modules/...` and
    /// break non-hoisted pnpm resolution.
    ///
    /// Default `false` — the no-shadow path (no `import.meta.glob` reachable
    /// from an island, the overwhelming common case) never sets it, so the
    /// native request keeps its default symlink behavior.
    /// `build_default_islands_payload` sets it only after
    /// it has materialised a shadow and remapped the island `source_path`s
    /// into it, and only when that shadow used symlink mode rather than
    /// copy-mode.
    pub preserve_symlinks: bool,

    /// Additional inline native bundler loaders keyed by extension.
    ///
    /// The command-layer config validator restricts values to loaders that do
    /// not emit sibling assets. A [`BTreeMap`] keeps the request order deterministic.
    pub loaders: BTreeMap<String, String>,

    /// Operator-authored bundler `define` expressions.
    ///
    /// Values are forwarded verbatim (string values therefore need to be
    /// pre-quoted JSON). Reserved mode keys are rejected by the command-layer
    /// config validator. A [`BTreeMap`] keeps the request order deterministic.
    pub define: BTreeMap<String, String>,

    /// Project-local module-worker entries to bundle beside the shared
    /// islands entry.
    ///
    /// The command layer discovers these entries from the islands graph and
    /// constructs each value through [`ModuleWorkerBundleEntry::new`], which
    /// derives the stable flat filename from the locked `zfb-types` naming
    /// contract. The native bundler implementation runs one non-splitting browser
    /// bundle pass per entry and returns the results through
    /// [`BundleOutput::workers`]. Empty by default, preserving the historical
    /// no-worker bundle path byte-for-byte.
    pub module_workers: Vec<ModuleWorkerBundleEntry>,
}

impl Default for BundleConfig {
    fn default() -> Self {
        Self {
            zudo_react_build: None,
            mode: BundleMode::Development,
            minify: false,
            sourcemap: true,
            outdir: PathBuf::from("dist"),
            base_url: "/".to_string(),
            client_router: false,
            module_labels: BTreeMap::new(),
            preserve_symlinks: false,
            loaders: BTreeMap::new(),
            define: BTreeMap::new(),
            module_workers: Vec::new(),
        }
    }
}

impl BundleConfig {
    pub fn with_zudo_react_build(mut self, build: Option<String>) -> Self {
        self.zudo_react_build = build;
        self
    }

    /// Set stable module labels keyed by the bundled source paths.
    pub fn with_module_labels(mut self, module_labels: BTreeMap<PathBuf, String>) -> Self {
        self.module_labels = module_labels;
        self
    }
    /// Production preset: minify on, sourcemap off.
    pub fn production() -> Self {
        Self {
            mode: BundleMode::Production,
            minify: true,
            sourcemap: false,
            ..Self::default()
        }
    }

    /// Dev preset: minify off, sourcemap on. Same as [`Default`].
    pub fn dev() -> Self {
        Self::default()
    }

    /// Override the output directory (chainable).
    pub fn with_outdir(mut self, outdir: impl Into<PathBuf>) -> Self {
        self.outdir = outdir.into();
        self
    }

    /// Override the public base URL (chainable).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Toggle minification (chainable).
    pub fn with_minify(mut self, minify: bool) -> Self {
        self.minify = minify;
        self
    }

    /// Toggle sourcemap emission (chainable).
    pub fn with_sourcemap(mut self, sourcemap: bool) -> Self {
        self.sourcemap = sourcemap;
        self
    }

    /// Toggle auto-inclusion of the `<ClientRouter />` runtime (chainable).
    ///
    /// See [`BundleConfig::client_router`].
    pub fn with_client_router(mut self, client_router: bool) -> Self {
        self.client_router = client_router;
        self
    }

    /// Toggle `preserve_symlinks` on the native bundle request (chainable).
    ///
    /// See [`BundleConfig::preserve_symlinks`] — set by the islands-shadow
    /// path (#1404/#1413) and left `false` everywhere else.
    pub fn with_preserve_symlinks(mut self, preserve_symlinks: bool) -> Self {
        self.preserve_symlinks = preserve_symlinks;
        self
    }

    /// Set additional inline native bundler loaders (chainable).
    pub fn with_loaders(mut self, loaders: BTreeMap<String, String>) -> Self {
        self.loaders = loaders;
        self
    }

    /// Set operator-authored raw native bundler define expressions (chainable).
    pub fn with_define(mut self, define: BTreeMap<String, String>) -> Self {
        self.define = define;
        self
    }

    /// Set the discovered module-worker bundle entries (chainable).
    pub fn with_module_workers(mut self, module_workers: Vec<ModuleWorkerBundleEntry>) -> Self {
        self.module_workers = module_workers;
        self
    }
}

/// One project-local module-worker entry to bundle as an islands companion.
///
/// `source_path` is the physical file the native bundler reads. It may point into the
/// command layer's preprocessing shadow, while `filename` is always derived
/// from the corresponding logical project path. Keeping those identities
/// separate lets rewritten/raw-expanded worker sources bundle from the
/// shadow without changing the stable URL contract seen by browser code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleWorkerBundleEntry {
    source_path: PathBuf,
    filename: String,
}

impl ModuleWorkerBundleEntry {
    /// Construct an entry using the shared path-derived filename contract.
    ///
    /// `logical_source_path` must be beneath `project_root`; `source_path`
    /// is the physical path handed to the native bundler (normally the same path, or its
    /// materialised islands-shadow counterpart).
    ///
    /// Delegates to [`Self::new_scoped`] with `first_party_root ==
    /// project_root`, so single-package projects keep byte-identical names.
    pub fn new(
        project_root: &Path,
        logical_source_path: &Path,
        source_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::new_scoped(project_root, project_root, logical_source_path, source_path)
    }

    /// Workspace-scoped variant of [`Self::new`] (issue #1677): accepts a
    /// `logical_source_path` that lives outside `project_root` but inside
    /// the widened `first_party_root` (a workspace sibling, issue #1664),
    /// minting the `worker--ws-`-prefixed workspace-relative companion name
    /// instead of failing. A project-local `logical_source_path` still gets
    /// the byte-identical unscoped name.
    pub fn new_scoped(
        project_root: &Path,
        first_party_root: &Path,
        logical_source_path: &Path,
        source_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        let filename = zfb_types::module_worker_filename_scoped(
            project_root,
            first_party_root,
            logical_source_path,
        )
        .map_err(|error| anyhow::anyhow!(error))?;
        Ok(Self {
            source_path: source_path.into(),
            filename,
        })
    }

    /// Physical source path the native bundler should bundle.
    pub fn source_path(&self) -> &Path {
        &self.source_path
    }

    /// Stable flat companion filename, including the `.js` extension.
    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// Native bundler entry-name template (the stable filename without `.js`).
    pub(crate) fn entry_name_template(&self) -> &str {
        self.filename
            .strip_suffix(".js")
            .expect("module-worker filename contract always ends in .js")
    }
}

/// One code-split chunk emitted alongside the entry by the bundler.
///
/// See [`BundleOutput::chunks`] for the full chunk contract. `filename`
/// is a **flat** basename (validated to contain no path separators and to
/// match the `islands-chunk-*` shape) carrying the native bundler's own content hash
/// — e.g. `islands-chunk-WOEGGERP.js`. `bytes` is the chunk's raw JS.
///
/// Downstream consumers (the prod pipeline, the dev server) MUST write
/// each chunk to the same directory as the entry under its `filename`
/// verbatim and MUST NOT rename it: the entry's `import("./<filename>")`
/// references are relative and resolve only when entry and chunk share
/// a directory under the un-renamed chunk name.
///
/// A chunk never imports the entry: only the entry is renamed downstream,
/// so its stable `islands.js` name does not exist in production.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleChunk {
    /// Flat, self-hashed chunk basename (e.g. `islands-chunk-WOEGGERP.js`).
    /// Never contains a path separator. Never to be renamed downstream.
    pub filename: String,

    /// The chunk's raw JS bytes, read back verbatim from the native bundler's
    /// staging outdir.
    pub bytes: Vec<u8>,
}

/// One non-entry resource emitted by the native bundler's locked browser-islands file
/// loaders.
///
/// Resources are deliberately distinct from code-split chunks and module
/// workers. They are opaque `.zfb-resource.mjs` glue or `.wasm` payloads that
/// the native bundler has already named and whose relative URLs have already been baked
/// into the islands entry. Downstream writers must therefore place them beside
/// the entry verbatim and must not re-hash, rename, or inspect their bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleResource {
    /// Flat, self-hashed resource basename, e.g.
    /// `islands-resource-zfb_md_wasm_bg-ABCDE.wasm`.
    pub filename: String,

    /// Raw file-loader output bytes, read back verbatim from the native bundler's
    /// staging directory.
    pub bytes: Vec<u8>,
}

/// Result of a successful [`ClientBundler::bundle`] call.
#[derive(Debug, Clone)]
pub struct BundleOutput {
    /// Bundled JS bytes, ready for hashing and shipping. The bundler
    /// carries these **in memory** — it does NOT write `islands.js` to
    /// disk. Downstream consumers own all disk writes:
    ///
    /// - Production: `ProductionAssetPipeline` hashes these bytes,
    ///   writes `dist/assets/islands-<hash>.js`, and rewrites HTML
    ///   references from `STABLE_ISLANDS_URL` to the hashed form in one
    ///   pass.
    /// - Dev server: the caller explicitly writes
    ///   `dist/assets/islands.js` from these bytes (matching the CSS
    ///   pipeline pattern) so `ServeDir` can serve the stable URL.
    pub bytes: Vec<u8>,

    /// Canonical on-disk path the caller should write the bytes to —
    /// the stable form `{outdir}/assets/islands.js`. Not written by the
    /// bundler; the caller uses this to know where to place the bytes.
    pub asset_path: PathBuf,

    /// Public URL the renderer should reference — the stable form
    /// `/assets/islands.js` (see `zfb_types::STABLE_ISLANDS_URL`).
    /// Computed via [`bundle_link_href`] from the asset path and the
    /// `base_url` in [`BundleConfig`].
    pub asset_url: String,

    /// Identifiers of the modules included in the bundle. Order is stable
    /// across runs for a given input.
    pub module_ids: Vec<ModuleId>,

    /// Code-split chunks emitted by the native bundler alongside the
    /// `islands.js` entry, one per shared/dynamically-imported module
    /// graph (see [`BundleChunk`]). Empty when the islands set has no
    /// dynamic `import()` — a zero-dynamic-import project yields exactly
    /// the entry and behaves identically to the pre-splitting build.
    ///
    /// ## Chunk contract (shared by native bundling, production shipping,
    /// and development serving)
    ///
    /// - The native bundler owns the content hash. The entry is emitted under the
    ///   stable name `islands.js`; chunks are
    ///   `islands-chunk-<hash>.js`,
    ///   **flat** in the same staging directory as the entry.
    /// - The entry references chunks via **relative** imports the native bundler bakes
    ///   into the JS (`import("./islands-chunk-<hash>.js")`). Because the
    ///   hash is the native bundler's, those names are content-stable across identical
    ///   rebuilds and the imports resolve as long as entry and chunks share
    ///   a directory.
    /// - **Downstream MUST NOT rename chunk files.** Only the *entry* is
    ///   later renamed by the prod pipeline (`islands.js` →
    ///   `islands-<hash>.js`); its relative chunk imports still resolve
    ///   because the chunks sit beside it under their un-renamed names.
    ///   Renaming a chunk would break the baked-in relative import.
    /// - **No chunk may import the entry.** Edges run entry → chunk and
    ///   chunk → chunk only. Chunks are written verbatim, so a chunk that
    ///   imported `./islands.js` would name a file production never
    ///   publishes (#4444). Code shared by the entry and a lazily imported
    ///   module therefore lives in a common chunk, never in the entry; a
    ///   bundler backend must be configured to keep it that way (the
    ///   Rolldown backend disables `merge_common_chunks`, #4448). The build
    ///   enforces this: after the splitting pass, an audit of the bundler's
    ///   metafile fails the build when any output, dynamic-entry facades
    ///   included, imports the entry (#4464).
    /// - Filenames here are validated flat (no path separators / `..`) and
    ///   `islands-chunk-*`-shaped before they reach this field; consumers
    ///   may write them under the entry's directory verbatim.
    pub chunks: Vec<BundleChunk>,

    /// Stable module-worker companions emitted by one non-splitting browser
    /// bundle pass per discovered worker entry.
    ///
    /// The [`BundleChunk`] byte/filename shape is reused, but workers live in
    /// a dedicated field so downstream code cannot confuse the stable
    /// `worker-*.js` URL contract with the native bundler's self-hashed
    /// `islands-chunk-*` class. Worker filenames are written verbatim beside
    /// the islands entry in production and development; only their `?v=` URL
    /// query changes when the first-party worker graph changes.
    pub workers: Vec<BundleChunk>,

    /// File-loader resources emitted by the shared browser-islands pass.
    ///
    /// This is empty unless a reachable island statically imports a
    /// `.zfb-resource.mjs` or `.wasm` file. Resource filenames are flat,
    /// self-hashed, metafile-backed names owned by the native bundler and are sorted
    /// deterministically before they reach this field.
    pub resources: Vec<BundleResource>,
}

/// Abstraction over "bundle this islands set into a single browser-ready
/// JS asset".
///
/// See the module-level docs for the swap-in story behind the trait.
pub trait ClientBundler {
    /// Bundle `islands` according to `config`. Must be deterministic for a
    /// given `(islands, config)` pair.
    fn bundle(&self, islands: &[Island], config: &BundleConfig) -> Result<BundleOutput>;
}

/// Build the public URL for the islands JS asset.
///
/// Mirrors `zfb_css::link_href` exactly — we don't depend on `zfb-css`,
/// but the behaviour is intentionally identical so the renderer can reach
/// for either helper interchangeably.
///
/// Examples:
/// ```
/// use std::path::PathBuf;
/// use zfb_islands::bundle_link_href;
///
/// let p = PathBuf::from("dist/assets/islands.js");
/// assert_eq!(bundle_link_href("/", &p), "/assets/islands.js");
/// assert_eq!(
///     bundle_link_href("https://cdn.example.com", &p),
///     "https://cdn.example.com/assets/islands.js",
/// );
/// ```
pub fn bundle_link_href(base_url: &str, asset_path: &Path) -> String {
    let filename = asset_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let trimmed = base_url.trim_end_matches('/');
    format!("{trimmed}/assets/{filename}")
}

/// One islands companion to ship verbatim alongside the entry.
///
/// Used for both self-hashed code-split chunks and stable module workers.
/// Mirrors [`BundleChunk`] but lives here as a separate type so the
/// `ProductionIslandsAsset` adapter stays self-contained without a
/// `zfb-build` dependency cycle. Callers (the bin crate) map each
/// element to `zfb_build::pipeline::CompanionFile` before handing
/// the payload to `AssetEmitterPayload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IslandsChunk {
    /// Flat basename (e.g. `islands-chunk-WOEGGERP.js` or
    /// `worker-src-s-search-d-ts.js`).
    pub filename: String,
    /// Raw JS bytes — verbatim, never rewritten or hashed.
    pub bytes: Vec<u8>,
}

/// One production islands resource companion to ship verbatim beside the
/// entry.
///
/// Kept as a separate public type from [`IslandsChunk`] so callers cannot
/// accidentally treat opaque file-loader outputs as JavaScript chunks or
/// workers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IslandsResource {
    /// Flat file-loader output basename.
    pub filename: String,
    /// Opaque resource bytes, never rewritten or renamed downstream.
    pub bytes: Vec<u8>,
}

/// Bytes-only payload describing the islands client bundle as a single
/// hashable production asset, ready for plugging into
/// `zfb_build::pipeline::prod::ProductionAssetPipeline` (S4 wiring).
///
/// The shape mirrors `zfb_build`'s `EmittedAsset` field-by-field but
/// stays in this crate to avoid a `zfb-islands → zfb-build` dep cycle
/// (`zfb-build` already imports — or will import via S4 — the islands
/// pipeline; the reverse direction would be circular). S4 lifts these
/// fields into a real `EmittedAsset` via the `Fn() -> Result<Option<…>>`
/// blanket impl on `AssetEmitter`, so no trait wrapper is needed here.
///
/// Per the S0 single-source-of-truth-for-hashing contract:
///
/// - `relative_path` is **stable** (`assets/islands.js`); the pipeline
///   inserts the content hash before the extension.
/// - `stable_url` is the unhashed public URL the renderer embeds
///   (`/assets/islands.js`); the pipeline rewrites every match in the
///   rendered HTML to the hashed form.
/// - `chunks`, `workers`, and `resources` carry three distinct verbatim
///   companion classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductionIslandsAsset {
    /// Bundled JS bytes — already minified per `BundleConfig::production`
    /// when constructed that way. The pipeline is opaque to the contents;
    /// it only hashes and ships them.
    pub bytes: Vec<u8>,

    /// Output path relative to `dist_root` — the stable form
    /// `assets/islands.js`. Must include the file extension; the
    /// pipeline splices the hash in before the extension.
    pub relative_path: PathBuf,

    /// The unhashed public URL the rendered HTML uses by default
    /// (`/assets/islands.js`). The pipeline rewrites every match of this
    /// string in HTML bodies with the hashed equivalent.
    pub stable_url: String,

    /// Code-split chunk companions emitted alongside the entry.
    ///
    /// Each must be shipped verbatim (no hashing, no renaming) to the
    /// same directory as the hashed entry so the entry's relative
    /// `import("./islands-chunk-<hash>.js")` references resolve.
    /// Empty for projects with no dynamic `import()`.
    pub chunks: Vec<IslandsChunk>,

    /// Stable module-worker companions emitted alongside the islands entry.
    /// These are shipped verbatim, never renamed or content-hashed.
    pub workers: Vec<IslandsChunk>,

    /// File-loader resource companions emitted alongside the islands entry.
    /// These are shipped verbatim under their native bundler-owned names so relative
    /// resource URLs in the entry continue to resolve after the entry itself
    /// receives its production hash.
    pub resources: Vec<IslandsResource>,
}

/// Run `bundler` over `islands` and return a bytes-only adapter payload
/// suitable for `ProductionAssetPipeline`.
///
/// **Empty input is a no-op** (with one exception). When `islands` is
/// empty (no reachable boundary targets were discovered) *and*
/// `config.client_router` is `false`, this returns `Ok(None)` *without*
/// invoking the bundler — so no empty asset is produced and the rendered
/// HTML stays free of a `<script>` tag pointing at a non-existent asset
/// (S3 acceptance criterion: islands emitter is a no-op when the project
/// has no islands).
///
/// The exception: when `config.client_router` is `true` the bundler runs
/// even on an empty `islands` slice, because the synthetic entry still
/// has to carry the `<ClientRouter />` runtime's side-effect import
/// (issue #289).
///
/// The bundler returns the entry JS bytes **in memory** via
/// [`BundleOutput::bytes`] — it does NOT write `islands.js` to disk.
/// This function packages those bytes with the canonical relative path +
/// stable URL constants from `zfb-types`. The stable filename / URL
/// match exactly what `STABLE_ISLANDS_FILENAME` / `STABLE_ISLANDS_URL`
/// declare so S1's head injection and S4's pipeline rewrite agree on
/// the same key.
pub fn build_production_islands_asset(
    bundler: &dyn ClientBundler,
    islands: &[Island],
    config: &BundleConfig,
) -> Result<Option<ProductionIslandsAsset>> {
    // Empty input is a no-op — UNLESS the project opts into
    // `<ClientRouter />` (issue #289). A purely static page that wants
    // View Transitions has no `"use client"` islands but still needs the
    // client-router runtime bundled, so the islands asset must be emitted
    // for the side-effect import alone.
    if islands.is_empty() && !config.client_router {
        return Ok(None);
    }

    let output = bundler
        .bundle(islands, config)
        .context("islands production emitter: bundler.bundle() failed")?;

    let bytes = output.bytes;

    let relative_path = PathBuf::from(DIST_ASSETS_DIR).join(STABLE_ISLANDS_FILENAME);

    let (live_chunks, dead_chunks) = split_reachable_chunks(&bytes, &output.workers, output.chunks);
    let resources = retain_reachable_resources(
        &bytes,
        &output.workers,
        &live_chunks,
        &dead_chunks,
        output.resources,
    );
    let chunks = live_chunks
        .into_iter()
        .map(|c| IslandsChunk {
            filename: c.filename,
            bytes: c.bytes,
        })
        .collect();

    let workers = output
        .workers
        .into_iter()
        .map(|worker| IslandsChunk {
            filename: worker.filename,
            bytes: worker.bytes,
        })
        .collect();

    let resources = resources
        .into_iter()
        .map(|resource| IslandsResource {
            filename: resource.filename,
            bytes: resource.bytes,
        })
        .collect();

    Ok(Some(ProductionIslandsAsset {
        bytes,
        relative_path,
        stable_url: STABLE_ISLANDS_URL.to_string(),
        chunks,
        workers,
        resources,
    }))
}

/// The chunks [`split_reachable_chunks`] keeps.
#[cfg(test)]
fn retain_reachable_chunks(
    entry: &[u8],
    workers: &[BundleChunk],
    chunks: Vec<BundleChunk>,
) -> Vec<BundleChunk> {
    split_reachable_chunks(entry, workers, chunks).0
}

/// Split the chunks into those the emitted code can still load and the rest (#5193).
///
/// Rolldown fixes the chunk set before the minifier drops dead branches, so a
/// dynamic `import()` whose only call site was eliminated (for example
/// `if (FLAG) import("./panel")` with `FLAG = false` imported from another
/// module) still leaves its chunk subtree behind. Its metafile keeps listing
/// the dead edge, so reachability is read from the final bytes instead: a
/// chunk is live when its flat, self-hashed filename appears in the entry, a
/// worker, or another live chunk. A textual match can only keep a chunk too
/// many, never drop one that is imported.
///
/// Each piece of code is scanned once for the `islands-chunk-` prefix, and the
/// name found there is looked up, so the cost is linear in the shipped bytes
/// rather than bytes times chunks. A chunk whose name does not have that shape
/// cannot be found this way and is always kept.
fn split_reachable_chunks(
    entry: &[u8],
    workers: &[BundleChunk],
    chunks: Vec<BundleChunk>,
) -> (Vec<BundleChunk>, Vec<BundleChunk>) {
    let mut live = vec![false; chunks.len()];
    let mut by_name: HashMap<&[u8], usize> = HashMap::new();
    let mut queue: Vec<&[u8]> = std::iter::once(entry)
        .chain(workers.iter().map(|worker| worker.bytes.as_slice()))
        .collect();
    for (index, chunk) in chunks.iter().enumerate() {
        let name = chunk.filename.as_bytes();
        if chunk_name_is_scannable(name) {
            by_name.insert(name, index);
        } else {
            live[index] = true;
            queue.push(chunk.bytes.as_slice());
        }
    }
    while let Some(code) = queue.pop() {
        for name in referenced_chunk_names(code) {
            if let Some(&index) = by_name.get(name) {
                if !live[index] {
                    live[index] = true;
                    queue.push(chunks[index].bytes.as_slice());
                }
            }
        }
    }
    chunks.into_iter().zip(live).fold(
        (Vec::new(), Vec::new()),
        |(mut kept, mut dropped), (chunk, live)| {
            if live {
                kept.push(chunk);
            } else {
                dropped.push(chunk);
            }
            (kept, dropped)
        },
    )
}

/// Drop the resources (for example `.wasm` payloads) that only dropped chunks
/// referenced (#5297). A resource is dropped only when its name appears in a
/// dropped chunk and nowhere in the entry, a worker or a live chunk; any other
/// resource is kept, so a textual match can only keep one too many.
fn retain_reachable_resources(
    entry: &[u8],
    workers: &[BundleChunk],
    live_chunks: &[BundleChunk],
    dead_chunks: &[BundleChunk],
    resources: Vec<BundleResource>,
) -> Vec<BundleResource> {
    if dead_chunks.is_empty() {
        return resources;
    }
    let mentions = |code: &[u8], name: &[u8]| {
        !name.is_empty() && code.windows(name.len()).any(|window| window == name)
    };
    resources
        .into_iter()
        .filter(|resource| {
            let name = resource.filename.as_bytes();
            let live = std::iter::once(entry)
                .chain(workers.iter().map(|worker| worker.bytes.as_slice()))
                .chain(live_chunks.iter().map(|chunk| chunk.bytes.as_slice()))
                .any(|code| mentions(code, name));
            live || !dead_chunks.iter().any(|chunk| mentions(&chunk.bytes, name))
        })
        .collect()
}

const CHUNK_NAME_PREFIX: &[u8] = b"islands-chunk-";

fn is_chunk_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'$')
}

fn chunk_name_is_scannable(name: &[u8]) -> bool {
    name.starts_with(CHUNK_NAME_PREFIX)
        && name.ends_with(b".js")
        && name.iter().copied().all(is_chunk_name_byte)
}

/// Every candidate chunk filename in `code`: for each `islands-chunk-` match,
/// each prefix of the following name run that ends in `.js` (so a reference
/// followed by `.map` or another name byte is still found).
fn referenced_chunk_names(code: &[u8]) -> impl Iterator<Item = &[u8]> + '_ {
    let mut position = 0;
    let mut pending: Vec<&[u8]> = Vec::new();
    std::iter::from_fn(move || loop {
        if let Some(name) = pending.pop() {
            return Some(name);
        }
        let start = position
            + code
                .get(position..)?
                .windows(CHUNK_NAME_PREFIX.len())
                .position(|window| window == CHUNK_NAME_PREFIX)?;
        let mut end = start + CHUNK_NAME_PREFIX.len();
        while end < code.len() && is_chunk_name_byte(code[end]) {
            end += 1;
        }
        position = start + CHUNK_NAME_PREFIX.len();
        let run = &code[start..end];
        pending.extend(
            (CHUNK_NAME_PREFIX.len() + 3..=run.len())
                .filter(|&len| run[..len].ends_with(b".js"))
                .map(|len| &run[..len]),
        );
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_equality_uses_path_and_name() {
        let a = Island::new("Counter", "/abs/components/Counter.tsx");
        let b = Island::new("Counter", "/abs/components/Counter.tsx");
        let c = Island::new("Counter", "/abs/components/Other.tsx");
        let d = Island::new("Other", "/abs/components/Counter.tsx");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }

    #[test]
    fn bundle_config_presets() {
        let prod = BundleConfig::production();
        assert_eq!(prod.mode, BundleMode::Production);
        assert!(prod.minify);
        assert!(!prod.sourcemap);

        let dev = BundleConfig::dev();
        assert_eq!(dev.mode, BundleMode::Development);
        assert!(!dev.minify);
        assert!(dev.sourcemap);
    }

    #[test]
    fn bundle_config_chainable() {
        let root = Path::new("/app");
        let worker = ModuleWorkerBundleEntry::new(
            root,
            &root.join("src/search.worker.ts"),
            "/shadow/src/search.worker.ts",
        )
        .unwrap();
        let cfg = BundleConfig::production()
            .with_outdir("build")
            .with_base_url("https://cdn.example.com/")
            .with_minify(false)
            .with_sourcemap(true)
            .with_loaders(BTreeMap::from([(".txt".to_string(), "text".to_string())]))
            .with_define(BTreeMap::from([(
                "__APP_NAME__".to_string(),
                "\"zfb\"".to_string(),
            )]))
            .with_module_workers(vec![worker]);
        assert_eq!(cfg.outdir, PathBuf::from("build"));
        assert_eq!(cfg.base_url, "https://cdn.example.com/");
        assert!(!cfg.minify);
        assert!(cfg.sourcemap);
        assert_eq!(cfg.mode, BundleMode::Production);
        assert_eq!(cfg.loaders.get(".txt").map(String::as_str), Some("text"));
        assert_eq!(
            cfg.define.get("__APP_NAME__").map(String::as_str),
            Some("\"zfb\"")
        );
        assert_eq!(cfg.module_workers.len(), 1);
        assert_eq!(
            cfg.module_workers[0].filename(),
            "worker-src-s-search-d-worker-d-ts.js"
        );
        assert_eq!(
            cfg.module_workers[0].source_path(),
            Path::new("/shadow/src/search.worker.ts")
        );
    }

    // ── workspace-scoped naming (issue #1677) ───────────────────────────────

    #[test]
    fn new_scoped_project_local_source_is_byte_identical_to_new() {
        let root = Path::new("/ws/apps/site");
        let logical = root.join("src/search.worker.ts");
        let via_new =
            ModuleWorkerBundleEntry::new(root, &logical, "/shadow/src/search.worker.ts").unwrap();
        let via_scoped = ModuleWorkerBundleEntry::new_scoped(
            root,
            Path::new("/ws"),
            &logical,
            "/shadow/src/search.worker.ts",
        )
        .unwrap();
        assert_eq!(via_new.filename(), via_scoped.filename());
        assert_eq!(via_new.filename(), "worker-src-s-search-d-worker-d-ts.js");
    }

    #[test]
    fn new_scoped_workspace_sibling_source_mints_ws_prefixed_name() {
        let project_root = Path::new("/ws/apps/site");
        let first_party_root = Path::new("/ws");
        let logical = first_party_root.join("packages/shared/worker.ts");
        let worker = ModuleWorkerBundleEntry::new_scoped(
            project_root,
            first_party_root,
            &logical,
            "/shadow/packages/shared/worker.ts",
        )
        .unwrap();
        assert_eq!(
            worker.filename(),
            "worker--ws-packages-s-shared-s-worker-d-ts.js"
        );
        assert_eq!(
            worker.filename(),
            zfb_types::module_worker_filename_scoped(project_root, first_party_root, &logical)
                .unwrap()
        );
        assert_eq!(
            worker.source_path(),
            Path::new("/shadow/packages/shared/worker.ts")
        );

        // A workspace-sibling target rejected by `new` (project-scoped)
        // still succeeds through `new_scoped`.
        assert!(ModuleWorkerBundleEntry::new(project_root, &logical, "/shadow/worker.ts").is_err());
    }

    #[test]
    fn link_href_normalises_trailing_slash() {
        // S0 contract: emitter writes the stable filename
        // `assets/islands.js`. Hashed forms are produced by
        // `ProductionAssetPipeline`, not by the bundler.
        let p = PathBuf::from("dist/assets/islands.js");
        assert_eq!(bundle_link_href("/", &p), "/assets/islands.js");
        assert_eq!(bundle_link_href("", &p), "/assets/islands.js");
        assert_eq!(
            bundle_link_href("https://cdn.example.com/", &p),
            "https://cdn.example.com/assets/islands.js"
        );
        assert_eq!(
            bundle_link_href("https://cdn.example.com", &p),
            "https://cdn.example.com/assets/islands.js"
        );
    }

    /// Test double for the S3 production-emitter adapter.
    ///
    /// Records every `bundle()` invocation so the no-islands no-op test
    /// can assert the bundler was never called. Returns a configured
    /// payload as in-memory bytes — the bundler does NOT write to disk
    /// (the caller owns disk writes per the new contract).
    struct RecordingBundler {
        payload: Vec<u8>,
        chunks: Vec<BundleChunk>,
        workers: Vec<BundleChunk>,
        resources: Vec<BundleResource>,
        calls: std::cell::Cell<usize>,
    }

    impl RecordingBundler {
        fn new(payload: impl Into<Vec<u8>>) -> Self {
            Self {
                payload: payload.into(),
                chunks: Vec::new(),
                workers: Vec::new(),
                resources: Vec::new(),
                calls: std::cell::Cell::new(0),
            }
        }

        fn with_companions(
            mut self,
            chunks: Vec<BundleChunk>,
            workers: Vec<BundleChunk>,
            resources: Vec<BundleResource>,
        ) -> Self {
            self.chunks = chunks;
            self.workers = workers;
            self.resources = resources;
            self
        }

        fn call_count(&self) -> usize {
            self.calls.get()
        }
    }

    impl ClientBundler for RecordingBundler {
        fn bundle(&self, islands: &[Island], config: &BundleConfig) -> Result<BundleOutput> {
            self.calls.set(self.calls.get() + 1);

            let asset_path = config
                .outdir
                .join(zfb_types::DIST_ASSETS_DIR)
                .join(zfb_types::STABLE_ISLANDS_FILENAME);
            let asset_url = bundle_link_href(&config.base_url, &asset_path);
            let module_ids = islands.iter().map(|i| i.component_name.clone()).collect();
            Ok(BundleOutput {
                bytes: self.payload.clone(),
                asset_path,
                asset_url,
                module_ids,
                chunks: self.chunks.clone(),
                workers: self.workers.clone(),
                resources: self.resources.clone(),
            })
        }
    }

    #[test]
    fn build_production_islands_asset_returns_none_when_no_islands() {
        // Acceptance criterion: with no islands the adapter must be a
        // no-op — the bundler is not invoked, no empty asset lands on
        // disk, and the rendered HTML keeps no stale `<script>` tag.
        let dir = tempfile::tempdir().unwrap();
        let bundler = RecordingBundler::new(b"unused".to_vec());
        let cfg = BundleConfig::default().with_outdir(dir.path().to_path_buf());

        let out = build_production_islands_asset(&bundler, &[], &cfg).unwrap();
        assert!(out.is_none(), "no islands → adapter must return None");
        assert_eq!(
            bundler.call_count(),
            0,
            "bundler.bundle() must not be invoked when islands slice is empty"
        );
        // No `assets/` directory was created — nothing was written.
        assert!(
            !dir.path().join(zfb_types::DIST_ASSETS_DIR).exists(),
            "no-islands case must not touch dist/assets/"
        );
    }

    #[test]
    fn build_production_islands_asset_runs_bundler_for_client_router_with_no_islands() {
        // Issue #289: a project that uses `<ClientRouter />` but has no
        // `"use client"` islands still needs the islands asset emitted so
        // the client-router runtime's side-effect import ships. The
        // empty-islands no-op must NOT fire when `config.client_router`
        // is true.
        let dir = tempfile::tempdir().unwrap();
        let payload = b"import \"@takazudo/zfb-runtime/client-router\";\n".to_vec();
        let bundler = RecordingBundler::new(payload.clone());
        let cfg = BundleConfig::default()
            .with_outdir(dir.path().to_path_buf())
            .with_client_router(true);

        let asset = build_production_islands_asset(&bundler, &[], &cfg)
            .unwrap()
            .expect("client_router=true → adapter runs even with zero islands");

        assert_eq!(
            bundler.call_count(),
            1,
            "bundler must run for a client-router-only project"
        );
        assert_eq!(asset.bytes, payload);
    }

    #[test]
    fn build_production_islands_asset_returns_bytes_and_stable_url() {
        // Happy path: non-empty islands → adapter runs the bundler,
        // reads the stable `assets/islands.js` bytes back, and packages
        // them with the canonical relative path + stable URL constants
        // from `zfb-types`. Hashing is `ProductionAssetPipeline`'s job
        // (S4); this adapter must NOT bake any hash into the URL or
        // path.
        let dir = tempfile::tempdir().unwrap();
        let payload = b"// bundled islands payload\nexport const x = 1;\n".to_vec();
        let bundler = RecordingBundler::new(payload.clone());
        let cfg = BundleConfig::default().with_outdir(dir.path().to_path_buf());
        let islands = vec![Island::new("Counter", "/abs/components/Counter.tsx")];

        let asset = build_production_islands_asset(&bundler, &islands, &cfg)
            .unwrap()
            .expect("non-empty islands → adapter returns Some(_)");

        assert_eq!(bundler.call_count(), 1);
        assert_eq!(asset.bytes, payload);
        assert_eq!(
            asset.relative_path,
            PathBuf::from(zfb_types::DIST_ASSETS_DIR).join(zfb_types::STABLE_ISLANDS_FILENAME)
        );
        assert_eq!(asset.stable_url, zfb_types::STABLE_ISLANDS_URL);
        // Stable URL must NOT carry a hash — the pipeline owns hashing.
        assert!(
            !asset.stable_url.contains('-') || asset.stable_url == zfb_types::STABLE_ISLANDS_URL,
            "adapter must emit the unhashed stable URL: got {}",
            asset.stable_url
        );
    }

    fn chunk(filename: &str, bytes: &str) -> BundleChunk {
        BundleChunk {
            filename: filename.into(),
            bytes: bytes.as_bytes().to_vec(),
        }
    }

    fn names(chunks: &[BundleChunk]) -> Vec<&str> {
        chunks.iter().map(|c| c.filename.as_str()).collect()
    }

    #[test]
    fn retain_reachable_chunks_drops_subtree_of_eliminated_dynamic_import() {
        // #5193: the minifier removed `if (ENABLED) import(...)`, so the entry
        // no longer names the panel chunk, which itself imports two more.
        let chunks = vec![
            chunk(
                "islands-chunk-PANEL1.js",
                r#"import{a}from"./islands-chunk-DEPA11.js";import("./islands-chunk-DEPB11.js");"#,
            ),
            chunk("islands-chunk-DEPA11.js", "export const a=1;"),
            chunk("islands-chunk-DEPB11.js", "export const b=2;"),
        ];
        let kept = retain_reachable_chunks(b"console.log(1);", &[], chunks);
        assert!(
            kept.is_empty(),
            "kept unreachable chunks: {:?}",
            names(&kept)
        );
    }

    #[test]
    fn retain_reachable_chunks_keeps_live_dynamic_subtree() {
        let chunks = vec![
            chunk(
                "islands-chunk-PANEL1.js",
                r#"import{a}from"./islands-chunk-DEPA11.js";import("./islands-chunk-DEPB11.js");"#,
            ),
            chunk("islands-chunk-DEPA11.js", "export const a=1;"),
            chunk("islands-chunk-DEPB11.js", "export const b=2;"),
        ];
        let kept = retain_reachable_chunks(
            br#"import("./islands-chunk-PANEL1.js").then(m=>m.mount());"#,
            &[],
            chunks.clone(),
        );
        assert_eq!(kept, chunks, "every live chunk keeps its bytes and order");
    }

    fn resource(filename: &str) -> BundleResource {
        BundleResource {
            filename: filename.into(),
            bytes: vec![0, 97, 115, 109],
        }
    }

    #[test]
    fn retain_reachable_resources_drops_only_what_dead_chunks_alone_name() {
        let live = [chunk(
            "islands-chunk-LIVE11.js",
            "u('./islands-resource-shared-A.wasm')",
        )];
        let dead = [chunk(
            "islands-chunk-DEAD11.js",
            "u('./islands-resource-dead-B.wasm');u('./islands-resource-shared-A.wasm')",
        )];
        let resources = vec![
            resource("islands-resource-dead-B.wasm"),
            resource("islands-resource-shared-A.wasm"),
            resource("islands-resource-entry-C.wasm"),
            resource("islands-resource-unnamed-D.wasm"),
        ];
        let kept = retain_reachable_resources(
            b"u('./islands-resource-entry-C.wasm')",
            &[],
            &live,
            &dead,
            resources,
        );
        let kept: Vec<&str> = kept.iter().map(|r| r.filename.as_str()).collect();
        // D is named nowhere; it is kept because nothing proves it dead.
        assert_eq!(
            kept,
            vec![
                "islands-resource-shared-A.wasm",
                "islands-resource-entry-C.wasm",
                "islands-resource-unnamed-D.wasm"
            ]
        );
    }

    #[test]
    fn retain_reachable_resources_keeps_everything_without_dead_chunks() {
        let resources = vec![resource("islands-resource-x-A.wasm")];
        let kept = retain_reachable_resources(b"", &[], &[], &[], resources.clone());
        assert_eq!(kept, resources);
    }

    #[test]
    fn retain_reachable_chunks_keeps_chunk_shared_with_a_live_import() {
        // DEAD1 and LIVE11 both import SHARED; only LIVE11 is still imported.
        let chunks = vec![
            chunk(
                "islands-chunk-DEAD11.js",
                r#"import"./islands-chunk-SHARED.js";"#,
            ),
            chunk(
                "islands-chunk-LIVE11.js",
                r#"import"./islands-chunk-SHARED.js";"#,
            ),
            chunk("islands-chunk-SHARED.js", "export const s=1;"),
        ];
        let kept = retain_reachable_chunks(br#"import("./islands-chunk-LIVE11.js");"#, &[], chunks);
        assert_eq!(
            names(&kept),
            vec!["islands-chunk-LIVE11.js", "islands-chunk-SHARED.js"]
        );
    }

    #[test]
    fn retain_reachable_chunks_follows_worker_references() {
        let workers = vec![chunk(
            "worker-src-s-a-d-ts.js",
            r#"import("./islands-chunk-WORKER.js");"#,
        )];
        let chunks = vec![chunk("islands-chunk-WORKER.js", "")];
        let kept = retain_reachable_chunks(b"", &workers, chunks);
        assert_eq!(names(&kept), vec!["islands-chunk-WORKER.js"]);
    }

    #[test]
    fn retain_reachable_chunks_keeps_chunks_it_cannot_scan_for() {
        // A name outside the `islands-chunk-*.js` shape is never dropped.
        let chunks = vec![
            chunk("other-AAAA.js", ""),
            chunk("islands-chunk-ODD$NAME.mjs", ""),
        ];
        let kept = retain_reachable_chunks(b"", &[], chunks.clone());
        assert_eq!(kept, chunks);
    }

    #[test]
    fn retain_reachable_chunks_finds_names_followed_by_name_bytes() {
        let chunks = vec![
            chunk("islands-chunk-MAPPED.js", ""),
            chunk("islands-chunk-QUERY1.js", ""),
            chunk("islands-chunk-TWICE1.js", ""),
        ];
        let entry = br#"//# sourceMappingURL=islands-chunk-MAPPED.js.map
import("./islands-chunk-QUERY1.js?v=1");islands-chunk-islands-chunk-TWICE1.js"#;
        let kept = retain_reachable_chunks(entry, &[], chunks.clone());
        assert_eq!(kept, chunks);
    }

    #[test]
    fn retain_reachable_chunks_ignores_a_longer_name_that_contains_a_dead_one() {
        let chunks = vec![
            chunk("islands-chunk-AB.js", ""),
            chunk("islands-chunk-XAB.js", ""),
        ];
        let kept = retain_reachable_chunks(br#"import("./islands-chunk-XAB.js")"#, &[], chunks);
        assert_eq!(names(&kept), vec!["islands-chunk-XAB.js"]);
    }

    #[test]
    fn build_production_islands_asset_prunes_unreachable_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let bundler = RecordingBundler::new(br#"import("./islands-chunk-LIVE11.js");"#.to_vec())
            .with_companions(
                vec![
                    chunk("islands-chunk-DEAD11.js", "export{}"),
                    chunk("islands-chunk-LIVE11.js", "export{}"),
                ],
                Vec::new(),
                Vec::new(),
            );
        let cfg = BundleConfig::production().with_outdir(dir.path());
        let asset = build_production_islands_asset(
            &bundler,
            &[Island::new("Panel", dir.path().join("Panel.tsx"))],
            &cfg,
        )
        .unwrap()
        .unwrap();
        let kept: Vec<&str> = asset.chunks.iter().map(|c| c.filename.as_str()).collect();
        assert_eq!(kept, vec!["islands-chunk-LIVE11.js"]);
    }

    #[test]
    fn build_production_islands_asset_keeps_companion_classes_separate() {
        let dir = tempfile::tempdir().unwrap();
        let bundler = RecordingBundler::new(b"import(\"./islands-chunk-AAAA.js\")".to_vec())
            .with_companions(
                vec![BundleChunk {
                    filename: "islands-chunk-AAAA.js".into(),
                    bytes: b"chunk".to_vec(),
                }],
                vec![BundleChunk {
                    filename: "worker-src-s-search-d-ts.js".into(),
                    bytes: b"worker".to_vec(),
                }],
                vec![BundleResource {
                    filename: "islands-resource-zfb_md_wasm_bg-AAAA.wasm".into(),
                    bytes: b"wasm".to_vec(),
                }],
            );
        let cfg = BundleConfig::production().with_outdir(dir.path());
        let asset = build_production_islands_asset(
            &bundler,
            &[Island::new("Search", dir.path().join("Search.tsx"))],
            &cfg,
        )
        .unwrap()
        .unwrap();

        assert_eq!(asset.chunks.len(), 1);
        assert_eq!(asset.chunks[0].filename, "islands-chunk-AAAA.js");
        assert_eq!(asset.workers.len(), 1);
        assert_eq!(asset.workers[0].filename, "worker-src-s-search-d-ts.js");
        assert_eq!(asset.workers[0].bytes, b"worker");
        assert_eq!(asset.resources.len(), 1);
        assert_eq!(
            asset.resources[0].filename,
            "islands-resource-zfb_md_wasm_bg-AAAA.wasm"
        );
        assert_eq!(asset.resources[0].bytes, b"wasm");
    }

    #[test]
    fn build_production_islands_asset_propagates_bundler_errors() {
        // Bundler failure surfaces as an error from the adapter (with
        // context wrapping it for the diagnostic chain). The adapter
        // must not swallow the failure into `Ok(None)` — that would be
        // indistinguishable from "no islands" and silently drop the
        // `<script>` tag.
        struct FailingBundler;
        impl ClientBundler for FailingBundler {
            fn bundle(&self, _: &[Island], _: &BundleConfig) -> Result<BundleOutput> {
                Err(anyhow::anyhow!("synthetic bundler failure"))
            }
        }

        let cfg = BundleConfig::default();
        let islands = vec![Island::new("Counter", "/abs/components/Counter.tsx")];
        let err = build_production_islands_asset(&FailingBundler, &islands, &cfg)
            .expect_err("bundler error must propagate");
        let chain: String = err
            .chain()
            .map(|e| format!("{e}"))
            .collect::<Vec<_>>()
            .join(" / ");
        assert!(
            chain.contains("synthetic bundler failure"),
            "underlying error must be in the chain: {chain}"
        );
    }

    #[test]
    fn build_production_islands_asset_does_not_write_to_disk() {
        // Acceptance criterion for zudolab/zzmod#497: the bundler returns
        // bytes in memory — `build_production_islands_asset` must NOT write
        // `dist/assets/islands.js` to disk. The duplicate stable + hashed
        // file pair was produced because the old `bundle()` implementation
        // wrote the stable file as a side effect; the new contract carries
        // bytes in `BundleOutput::bytes` only.
        let dir = tempfile::tempdir().unwrap();
        let payload = b"export const x = 1;\n".to_vec();
        let bundler = RecordingBundler::new(payload.clone());
        let cfg = BundleConfig::default().with_outdir(dir.path().to_path_buf());
        let islands = vec![Island::new("Counter", "/abs/components/Counter.tsx")];

        let asset = build_production_islands_asset(&bundler, &islands, &cfg)
            .unwrap()
            .expect("non-empty islands → adapter returns Some(_)");

        // The bytes arrive in memory.
        assert_eq!(asset.bytes, payload);
        // Nothing was written to dist/assets/ — no islands.js on disk.
        assert!(
            !dir.path().join(zfb_types::DIST_ASSETS_DIR).exists(),
            "build_production_islands_asset must not write to disk; \
             dist/assets/ must not exist after a production bundle pass"
        );
    }
}
