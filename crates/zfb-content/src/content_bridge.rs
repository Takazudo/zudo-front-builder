//! Compile-side content snapshot.
//!
//! This module defines the per-entry snapshot the build walks and compiles
//! each collection into: frontmatter, body and the compiled module
//! specifier the bundler uses to key each entry's prepared representation.
//! It is the bundler's compile and cache input. What pages read is the
//! metadata-only [`crate::content_index`] the generated entry hands to the
//! snapshot provider behind `ctx.content` (`@takazudo/zfb/content`).
//!
//! # Determinism
//!
//! [`build_snapshot`] is deterministic: collections are keyed in a
//! [`BTreeMap`] (sorted ascending by collection name) and each
//! collection's `Vec<EntrySnapshot>` is sorted ascending by slug. Two
//! calls with the same `[CollectionConfig]` input always produce
//! byte-identical `serde_json` output, which the build cache relies on.
//!
//! # Why a parallel walker
//!
//! [`crate::collection::walk_collection`] is generic over `T: Validate`,
//! which is exactly what build-time consumers want when they *have* a
//! schema. The bridge does not — it ships the raw frontmatter as
//! `serde_json::Value` so the JS side can read whatever fields a TSX
//! page asks for. To reuse the existing walker without duplicating the
//! filesystem-traversal logic, we wrap [`serde_json::Value`] in a
//! transparent `UntypedFrontmatter` newtype that implements
//! [`garde::Validate`] as a no-op, then convert each `Entry<UntypedFrontmatter>`
//! into an `EntrySnapshot`. This keeps `walk_collection` as the single
//! source of truth for slug derivation, rel_path computation,
//! frontmatter parsing, and `module_specifier` generation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::collection::{
    walk_collection_warmed, CollectionError, CollectionFilter, Entry, WalkOptions,
};
use crate::compile_warm_up::WarmUp;
use crate::pipeline_spec::PipelineSpec;
use crate::render_metadata::{region_id_addresses, RenderRegionMetadata};

/// A single content entry, in the shape the JS bridge sees.
///
/// All paths are normalized to forward-slash strings so the JSON
/// serialization is platform-independent. `frontmatter` is the parsed
/// frontmatter as JSON (YAML for `.md`/`.mdx`, the `export const
/// frontmatter` literal for `.tsx`). `body` is the markdown body for
/// `.md`/`.mdx` and the empty string for `.tsx` (TSX has no separate
/// markdown body).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntrySnapshot {
    /// Slug from the file stem (no extension).
    pub slug: String,
    /// Parsed frontmatter as JSON. `Null` when the source had none.
    pub frontmatter: JsonValue,
    /// Markdown body. Empty string for TSX entries.
    pub body: String,
    /// Stable specifier addressing the compiled module
    /// (`mdx://collection/slug#hash` or `tsx://collection/slug#hash`).
    pub module_specifier: String,
    /// Path relative to the collection root, normalized to use `/`
    /// separators so JSON output is stable across OSes.
    pub rel_path: String,
    /// Render-artifact metadata for this entry's content region — the
    /// `{ headings, source_digest }` payload the artifact writer joins
    /// against, keyed by [`Self::module_specifier`] (issue #2423).
    ///
    /// **Opt-in and off by default.** Populated only when the caller
    /// passes [`SnapshotOptions::render_metadata`], and only for markdown
    /// entries (a `.tsx` entry is not a compiled markdown module and
    /// never gets a render artifact). `skip_serializing_if` keeps the
    /// serialized snapshot BYTE-IDENTICAL to the pre-#2423 shape while
    /// the feature is off — the snapshot is embedded in the worker bundle
    /// and hashed by the build cache, so no existing consumer may see new
    /// bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_metadata: Option<RenderRegionMetadata>,
}

/// A point-in-time snapshot of every configured collection.
///
/// Collections are stored in a [`BTreeMap`] so iteration order is
/// deterministic (sorted ascending by collection name). Each
/// collection's `Vec<EntrySnapshot>` is sorted ascending by slug.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentSnapshot {
    /// Sorted map of collection name → entries.
    pub collections: BTreeMap<String, Vec<EntrySnapshot>>,
}

impl ContentSnapshot {
    /// Look up a collection by name, the Rust counterpart of the JS
    /// `ctx.content.list(name)` call.
    ///
    /// `call_site` is caller-supplied (e.g. the TSX page module path) so
    /// the error can point back at the code that asked for a bad name.
    /// zfb-content has no JS stack and no config knowledge, so it cannot
    /// recover this itself — pass it in.
    ///
    /// # Errors
    ///
    /// Returns [`BridgeError::UnknownCollection`] when `name` is not a
    /// key in [`ContentSnapshot::collections`]. The error lists every
    /// registered collection name, sorted (the `BTreeMap` iteration
    /// order is already sorted, so this is deterministic for free).
    pub fn get_collection(
        &self,
        name: &str,
        call_site: &Path,
    ) -> Result<&[EntrySnapshot], BridgeError> {
        self.collections
            .get(name)
            .map(Vec::as_slice)
            .ok_or_else(|| BridgeError::UnknownCollection {
                call_site: call_site.to_path_buf(),
                name: name.to_string(),
                available: self.collections.keys().cloned().collect(),
            })
    }

    /// Resolve [`RenderRegionMetadata`] by region id — the metadata
    /// channel the render-artifact writer joins against (issue #2423).
    ///
    /// `region_id` may carry the `#<hash8>` fragment or omit it; both
    /// spellings are live in-tree (see
    /// [`crate::render_metadata::region_id_addresses`]).
    ///
    /// Returns `None` when nothing matches, when the snapshot was built
    /// without [`SnapshotOptions::render_metadata`], and — deliberately —
    /// when a HASH-LESS `region_id` matches more than one entry. That
    /// collision is reachable because a specifier's `<collection>` segment
    /// is the file's PARENT DIRECTORY name, not the configured collection
    /// name: `guides/intro.md` in two different collections both mint
    /// `mdx://guides/intro`. Picking one arbitrarily would write that
    /// region's headings into the other's artifact, so this fails closed.
    ///
    /// Linear in the number of entries. Callers resolving many region ids
    /// over one snapshot should hoist an index keyed by
    /// [`EntrySnapshot::module_specifier`] rather than call this per route.
    #[must_use]
    pub fn render_metadata_for(&self, region_id: &str) -> Option<&RenderRegionMetadata> {
        let mut matched: Option<&EntrySnapshot> = None;
        for entry in self.collections.values().flatten() {
            if !region_id_addresses(&entry.module_specifier, region_id) {
                continue;
            }
            // Ambiguity is counted over MATCHING ENTRIES, not over
            // entries that happen to carry metadata: a second match means
            // the id does not identify one region, whatever it resolved to.
            if matched.is_some() {
                return None;
            }
            matched = Some(entry);
        }
        matched.and_then(|e| e.render_metadata.as_ref())
    }
}

/// Configuration for one content collection in the snapshot.
///
/// `name` is the public-facing collection name JS code uses with
/// `ctx.content.list(name)`. `root` is the directory the walker scans —
/// any `.md`, `.mdx`, or `.tsx` file under it becomes an
/// [`EntrySnapshot`]. A non-existent `root` is treated as an empty
/// collection (matches [`walk_collection`] today; documented on
/// [`build_snapshot`]).
#[derive(Debug, Clone, Default)]
pub struct CollectionConfig {
    /// Public collection name (the key in [`ContentSnapshot::collections`]).
    pub name: String,
    /// Directory containing the collection's source files.
    pub root: PathBuf,
    /// Optional include globs (Astro-style). When `Some` and non-empty,
    /// the walker keeps only entries whose relative path matches at
    /// least one pattern. See [`crate::collection::CollectionFilter`]
    /// for the full semantics.
    pub include: Option<Vec<String>>,
    /// Optional exclude globs. Applied AFTER `include`. See
    /// [`crate::collection::CollectionFilter`].
    pub exclude: Option<Vec<String>>,
    /// Optional suffix to strip from each kept entry's slug + module
    /// specifier. MUST match the bundler's
    /// `ContentCollectionSpec::id_strip_suffix` exactly so the snapshot
    /// specifier and the bundler's bridge-map key stay byte-identical.
    pub id_strip_suffix: Option<String>,
}

impl CollectionConfig {
    /// Convenience constructor (no filters). Use field-init shorthand
    /// (`CollectionConfig { name, root, include: Some(..), .. }`) or
    /// the with_* builders for filtered collections.
    pub fn new(name: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            root: root.into(),
            include: None,
            exclude: None,
            id_strip_suffix: None,
        }
    }

    /// Builder: replace `include` globs.
    #[must_use]
    pub fn with_include(mut self, patterns: Option<Vec<String>>) -> Self {
        self.include = patterns;
        self
    }

    /// Builder: replace `exclude` globs.
    #[must_use]
    pub fn with_exclude(mut self, patterns: Option<Vec<String>>) -> Self {
        self.exclude = patterns;
        self
    }

    /// Builder: replace `id_strip_suffix`.
    #[must_use]
    pub fn with_id_strip_suffix(mut self, suffix: Option<String>) -> Self {
        self.id_strip_suffix = suffix;
        self
    }
}

/// Opt-in switches that change what a built [`ContentSnapshot`] carries.
///
/// [`Default`] is every switch OFF, which reproduces the pre-#2423
/// snapshot BYTE-FOR-BYTE — that is the contract the whole struct exists
/// to make explicit rather than implicit in global state. Every field
/// here is expected to be resolved from one config flag by the command
/// layer; nothing in this crate reads configuration on its own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SnapshotOptions {
    /// Populate [`EntrySnapshot::render_metadata`] for markdown entries
    /// (`emitRenderArtifacts` in `zfb.config.ts`). Off means the field is
    /// `None` everywhere and is skipped during serialization.
    pub render_metadata: bool,
    /// `zfb dev` (#5327): see [`crate::entry_gate`].
    pub entry_gate: Option<&'static crate::entry_gate::EntryGate>,
}

/// Errors produced by [`build_snapshot`].
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    /// Underlying collection walker failed (IO, frontmatter parse, MDX
    /// compile, schema). The variant is per-collection so the caller
    /// can tell which collection blew up.
    #[error("collection `{collection}` failed to walk: {source}")]
    Walk {
        /// Name of the failing collection.
        collection: String,
        /// Source error from the walker.
        #[source]
        source: CollectionError,
    },
    /// Pipeline configuration failed (e.g. loading a `themesDir` before the
    /// walk starts).
    #[error("{0}")]
    PipelineConfig(String),
    /// [`ContentSnapshot::get_collection`] was asked for a name that
    /// isn't a key in [`ContentSnapshot::collections`]. Mirrors the
    /// `ctx.content.list(name)` failure mode on the JS side, which rejects
    /// with a `ContentError` coded `unknown-collection`.
    #[error(
        "unknown collection `{name}` requested from {call_site}: available collections are: {available}",
        call_site = call_site.display(),
        available = available.join(", ")
    )]
    UnknownCollection {
        /// Caller-supplied path pointing at the code that requested `name`
        /// (e.g. the TSX page module). Not recoverable inside
        /// zfb-content — passed in by the caller.
        call_site: PathBuf,
        /// The collection name that was requested and not found.
        name: String,
        /// Every registered collection name, sorted ascending.
        available: Vec<String>,
    },
    /// Two entries in the same collection derived the same slug (e.g.
    /// `foo.md` and `foo.tsx` sitting side by side) — `ctx.content.get` would
    /// otherwise resolve to whichever one the arbitrary walk/sort order
    /// happened to place last, silently dropping the other. Caught right
    /// after the slug-ascending sort in [`build_snapshot_with_config`].
    #[error(
        "collection `{collection}` has two entries with the same slug {slug:?}: {rel_path_a} and {rel_path_b}"
    )]
    DuplicateSlug {
        /// Name of the collection containing the collision.
        collection: String,
        /// The slug shared by both entries.
        slug: String,
        /// `rel_path` of the first colliding entry (sort order).
        rel_path_a: String,
        /// `rel_path` of the second colliding entry (sort order).
        rel_path_b: String,
    },
}

/// Build a deterministic [`ContentSnapshot`] from the configured
/// collections, using the **default** pipeline shape (no theme override,
/// no strip-md-ext, no resolve-links).
///
/// **Most callers should prefer [`build_snapshot_with_config`]**, which
/// accepts the shared [`PipelineSpec`] carrying the bundler's
/// pipeline knobs. This zero-arg form exists for unit tests and
/// fixture-based call sites that don't enable any of the optional
/// pipeline plugins; it produces snapshot hashes that only match the
/// bundler when the bundler is also using the default pipeline shape.
///
/// See [`build_snapshot_with_config`] for full semantics.
///
/// # Errors
///
/// Returns [`BridgeError::Walk`] if any underlying walker call fails.
pub fn build_snapshot(collections: &[CollectionConfig]) -> Result<ContentSnapshot, BridgeError> {
    build_snapshot_with_config(collections, &PipelineSpec::default())
}

/// Build a deterministic [`ContentSnapshot`] from the configured
/// collections, using a pipeline whose shape matches the bundler's.
///
/// Walks each collection in `collections` via [`walk_collection`],
/// driving the walker through a fresh-per-collection [`Pipeline`] built
/// from `pipeline_config` so the resulting JSX (and the
/// [`module_specifier`](EntrySnapshot::module_specifier) hash baked
/// from it) is **byte-identical** to what the bundler emits in
/// `crates/zfb-build/src/bundler.rs`. Snapshot specifiers MUST agree
/// with the bundler's keys byte-for-byte; otherwise the bundler cannot
/// reuse the compiled module for that entry.
///
/// The pipeline shape is described by the shared [`PipelineSpec`] —
/// the same type the bundler carries on its `BundlerInput` — and built
/// through the single [`PipelineSpec::build_pipeline`] path, so the two
/// surfaces structurally cannot diverge (zfb#188 / #917).
///
/// Per-collection instantiation matters because some default plugins
/// (notably `HeadingLinksPlugin`) carry per-document state (the
/// slug-dedupe `seen` map). Reusing one pipeline across collections
/// would mean a heading like "Intro" in collection B would slugify to
/// `intro-1` if collection A already used `intro`, leaking unrelated
/// collections' headings into B's compiled JSX (and into the hash that
/// drives `module_specifier`). The bundler's
/// `materialise_*` helpers also instantiate one pipeline per
/// collection; this walker matches that shape.
///
/// Each entry is converted into an [`EntrySnapshot`] and the resulting
/// `Vec` is inserted into a [`BTreeMap`] keyed by collection name.
///
/// Sort order:
/// - top-level: collection name ascending (free, courtesy of `BTreeMap`).
/// - per-collection: slug ascending (explicitly sorted; the walker's
///   own ordering is by `rel_path` which can differ from slug when
///   files live in nested directories).
///
/// # Missing collection roots
///
/// A `CollectionConfig` whose `root` does not exist on disk is treated
/// as an empty collection (zero entries). This matches the behavior of
/// [`walk_collection`] / `collect_collection_files`, which return
/// `Ok(())` for absent directories. Tests cover this contract so
/// regressions are loud.
///
/// # Errors
///
/// Returns [`BridgeError::Walk`] if any underlying walker call fails
/// (typically a malformed frontmatter, schema validation failure, or
/// MDX compile error inside one of the configured roots).
pub fn build_snapshot_with_config(
    collections: &[CollectionConfig],
    pipeline_config: &PipelineSpec,
) -> Result<ContentSnapshot, BridgeError> {
    build_snapshot_with_options(collections, pipeline_config, SnapshotOptions::default())
}

/// Build a snapshot like [`build_snapshot_with_config`], with the opt-in
/// switches in `options` applied.
///
/// The only switch today is [`SnapshotOptions::render_metadata`], which
/// attaches `{ headings, source_digest }` to every MARKDOWN entry (issue
/// #2423). `.tsx` entries are skipped: they are not compiled markdown
/// modules, have no headings, and never produce a render artifact.
///
/// With `options == SnapshotOptions::default()` this is byte-for-byte
/// [`build_snapshot_with_config`] — the walk, the sort, the duplicate
/// check, and the serialized bytes are all unchanged.
///
/// # Errors
///
/// Same as [`build_snapshot_with_config`].
pub fn build_snapshot_with_options(
    collections: &[CollectionConfig],
    pipeline_config: &PipelineSpec,
    options: SnapshotOptions,
) -> Result<ContentSnapshot, BridgeError> {
    build_snapshot_with_options_and_cache(
        collections,
        pipeline_config,
        options,
        crate::mdx_jsx_emit::MdxModuleCache::process_global(),
    )
}

/// Build a snapshot using an explicit compile cache shared with the build's
/// other MDX consumers. Existing wrappers retain the process-global dev cache.
///
/// # Errors
/// Same as [`build_snapshot_with_config`].
pub fn build_snapshot_with_options_and_cache(
    collections: &[CollectionConfig],
    pipeline_config: &PipelineSpec,
    options: SnapshotOptions,
    cache: &crate::mdx_jsx_emit::MdxModuleCache,
) -> Result<ContentSnapshot, BridgeError> {
    build_snapshot_warmed(
        collections,
        pipeline_config,
        options,
        cache,
        WarmUp::new(pipeline_config),
    )
}

/// [`build_snapshot_with_options_and_cache`] with an explicit warm-up, so
/// tests can compare worker counts.
pub(crate) fn build_snapshot_warmed(
    collections: &[CollectionConfig],
    pipeline_config: &PipelineSpec,
    options: SnapshotOptions,
    cache: &crate::mdx_jsx_emit::MdxModuleCache,
    warm: WarmUp<'_>,
) -> Result<ContentSnapshot, BridgeError> {
    let mut out: BTreeMap<String, Vec<EntrySnapshot>> = BTreeMap::new();

    for cfg in collections {
        let mut pipeline = pipeline_config
            .build_pipeline()
            .map_err(|e| BridgeError::PipelineConfig(e.to_string()))?;

        // The bridge ships frontmatter as raw JSON, so we walk with the
        // no-op `UntypedFrontmatter` schema. See module-level docs for
        // why the parallel walker is implemented as a `T` substitution
        // rather than a duplicate FS traversal.
        //
        // `walk_collection_with_cache_and_filter` resets the pipeline's
        // per-entry state before each file (zfb#188-followup), so any
        // stateful plugin in the chain — `HeadingLinksPlugin`'s slug
        // counter included — starts fresh per document, matching the
        // bundler's `materialise_*` walk loop.
        //
        // The configured include / exclude / idStripSuffix MUST match
        // the bundler's `ContentCollectionSpec` exactly — otherwise
        // the snapshot's `module_specifier` and the bundler's bridge
        // map key disagree and every `bridge.get(spec)` lookup misses.
        let filter = CollectionFilter::new(
            cfg.include.as_deref(),
            cfg.exclude.as_deref(),
            cfg.id_strip_suffix.as_deref(),
        )
        .map_err(|source| BridgeError::Walk {
            collection: cfg.name.clone(),
            source,
        })?;
        // The caller's compile cache serves unchanged entries on re-walks
        // and is shared with the bundler's `materialise_*`
        // passes, which compile the same bodies through identically
        // configured pipelines. The cache keys on
        // (input, pipeline-config fingerprint, per-file context — the
        // resolve-links source_dir, zfb#939) and re-derives the
        // specifier per path, so cross-config or cross-file aliasing is
        // impossible; uncacheable pipelines (filesystem-reading
        // features) transparently bypass it.
        let entries: Vec<Entry<UntypedFrontmatter>> = walk_collection_warmed(
            &cfg.root,
            Some(cache),
            Some(&mut pipeline),
            &filter,
            // The walker owns the markdown-only rule and the skip: with
            // this off it computes no digest and retains no headings,
            // rather than computing both for this loop to drop (#2431).
            WalkOptions {
                render_metadata: options.render_metadata,
                entry_gate: options.entry_gate,
            },
            Some(warm),
        )
        .map_err(|source| BridgeError::Walk {
            collection: cfg.name.clone(),
            source,
        })?;
        // `pipeline` is intentionally NOT drained here — the snapshot walk
        // runs first and its per-collection pipelines are dropped undrained.
        // Compile-cache replay (`mdx_jsx_emit.rs` — `replay_markdown_diagnostics`)
        // re-injects the same diagnostics into the bundler's walk when it hits
        // cached entries, so bundler-only reporting is sufficient and avoids
        // double-reporting the same finding on every dev tick (A1 decision,
        // zfb#951; implementation in zfb#953).

        let mut snapshots: Vec<EntrySnapshot> = entries
            .into_iter()
            .map(|e| EntrySnapshot {
                slug: e.slug,
                frontmatter: e.data.0,
                body: e.body,
                module_specifier: e.module_specifier,
                rel_path: rel_path_to_string(&e.rel_path),
                render_metadata: e.render_metadata,
            })
            .collect();

        // Sort by slug ascending. `walk_collection` already sorts by
        // rel_path, but slugs and rel_paths can disagree (nested dirs,
        // different file extensions on the same slug, etc.) so we
        // re-sort explicitly to match the documented bridge contract.
        snapshots.sort_by(|a, b| a.slug.cmp(&b.slug));

        // A duplicate slug (e.g. `foo.md` + `foo.tsx`) would otherwise
        // silently coexist in the sorted vec, and `ctx.content.get` would
        // resolve to whichever one the sort happened to place first —
        // arbitrary from the caller's point of view. Adjacent-pair scan
        // is sufficient because the vec is already slug-sorted: any two
        // entries sharing a slug are neighbours.
        if let Some(w) = snapshots.windows(2).find(|w| w[0].slug == w[1].slug) {
            return Err(BridgeError::DuplicateSlug {
                collection: cfg.name.clone(),
                slug: w[0].slug.clone(),
                rel_path_a: w[0].rel_path.clone(),
                rel_path_b: w[1].rel_path.clone(),
            });
        }

        out.insert(cfg.name.clone(), snapshots);
    }

    let snapshot = ContentSnapshot { collections: out };
    log_snapshot_size_if_requested(&snapshot);
    Ok(snapshot)
}

/// If `ZFB_DEBUG_SNAPSHOT` is set to a truthy value (`1` or `true`,
/// case-insensitive), print a one-line summary of the serialized
/// snapshot size to stderr. Anything else (unset, empty, `0`, `false`,
/// or unrecognized) is a no-op.
///
/// Used to monitor V8 RAM pressure: zfb embeds the full content
/// snapshot in the embedded V8 host at build time, so the byte size
/// reported here is roughly what gets held in V8 during render. See
/// the "Limits" section of the project README.
///
/// Failure is silent on purpose — debug telemetry must never panic the
/// build. If `serde_json::to_string` ever returns `Err` (it cannot for
/// our shape, which contains no NaN/non-string keys), we just skip the
/// log line.
fn log_snapshot_size_if_requested(snap: &ContentSnapshot) {
    if !debug_snapshot_enabled() {
        return;
    }
    let entries: usize = snap.collections.values().map(|v| v.len()).sum();
    let bytes = match serde_json::to_string(snap) {
        Ok(s) => s.len(),
        Err(_) => return,
    };
    // Round up so a 1-byte snapshot still reports as 1 KB rather than 0.
    let kb = bytes.div_ceil(1024);
    eprintln!("content snapshot: {entries} entries / {kb} KB");
}

/// Read `ZFB_DEBUG_SNAPSHOT` and decide whether to emit the debug line.
/// Truthy values: `1`, `true` (case-insensitive). Everything else —
/// including unset, empty string, and unrecognized values like `yes` —
/// is treated as off so a stray export does not change build output.
///
/// Public so the CLI can avoid building a snapshot purely for telemetry
/// when the flag is off.
pub fn debug_snapshot_enabled() -> bool {
    std::env::var("ZFB_DEBUG_SNAPSHOT")
        .ok()
        .as_deref()
        .map(parse_debug_truthy)
        .unwrap_or(false)
}

/// Pure parser for the `ZFB_DEBUG_SNAPSHOT` value. Split out from
/// [`debug_snapshot_enabled`] so the truthiness rule is testable
/// without mutating process-global env state.
fn parse_debug_truthy(raw: &str) -> bool {
    let t = raw.trim();
    t.eq_ignore_ascii_case("1") || t.eq_ignore_ascii_case("true")
}

// -----------------------------------------------------------------------------
// internals
// -----------------------------------------------------------------------------

/// Newtype wrapper around [`serde_json::Value`] that satisfies the
/// `T: DeserializeOwned + garde::Validate<Context = ()>` bound on
/// [`walk_collection`] without imposing any schema. `#[serde(transparent)]`
/// makes deserialization equivalent to deserializing the inner Value.
#[derive(Debug, Clone, Deserialize)]
#[serde(transparent)]
struct UntypedFrontmatter(JsonValue);

impl garde::Validate for UntypedFrontmatter {
    type Context = ();

    fn validate_into(
        &self,
        _ctx: &Self::Context,
        _parent: &mut dyn FnMut() -> garde::Path,
        _report: &mut garde::Report,
    ) {
        // Bridge accepts any frontmatter shape — schema validation is a
        // build-time concern handled elsewhere (e.g. typed
        // walk_collection callers).
    }
}

/// Render a `Path` (relative) as a forward-slash string. `walk_collection`
/// builds rel_paths via `Path::strip_prefix`, which on Windows would emit
/// backslashes. Forcing `/` here keeps the JSON snapshot identical across
/// platforms — important for the determinism / cache-key contract.
fn rel_path_to_string(p: &std::path::Path) -> String {
    p.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str().map(str::to_owned),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

// -----------------------------------------------------------------------------
// tests
// -----------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::Pipeline;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Self-cleaning temp dir helper (mirrors the one in `collection.rs`).
    struct TmpDir {
        path: PathBuf,
    }

    impl TmpDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "zfb-content-bridge-{label}-{nanos}-{n}-{pid}",
                pid = std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create tmp dir");
            Self { path: dir }
        }
        fn write(&self, rel: &str, contents: &str) -> PathBuf {
            let p = self.path.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("create parent");
            }
            fs::write(&p, contents).expect("write file");
            p
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn md(title: &str) -> String {
        format!("---\ntitle: \"{title}\"\n---\nbody for {title}\n")
    }

    #[cfg(feature = "compiler")]
    fn tsx(title: &str) -> String {
        format!(
            "export const frontmatter = {{ title: '{title}' }};\n\
             export default function Page() {{ return null; }}\n"
        )
    }

    fn hash_canonical(snap: &ContentSnapshot) -> String {
        // serde_json on a `BTreeMap` emits keys in sorted order, and
        // each entry vec is already sorted by slug. The serializer is
        // therefore canonical for our purposes: identical input →
        // identical bytes.
        let s = serde_json::to_string(snap).expect("snapshot serializes");
        let mut h = Sha256::new();
        h.update(s.as_bytes());
        hex::encode(h.finalize())
    }

    #[test]
    #[cfg(feature = "compiler")]
    fn build_snapshot_is_deterministic_under_repeated_calls() {
        let tmp = TmpDir::new("determinism");
        // Two collections, each with multiple entries. Mixed kinds.
        tmp.write("blog/alpha.md", &md("Alpha"));
        tmp.write("blog/zulu.mdx", &md("Zulu"));
        tmp.write("blog/mike.tsx", &tsx("Mike"));
        tmp.write("docs/intro.md", &md("Intro"));
        tmp.write("docs/advanced.mdx", &md("Advanced"));

        let cfgs = vec![
            CollectionConfig::new("blog", tmp.path.join("blog")),
            CollectionConfig::new("docs", tmp.path.join("docs")),
        ];

        let s1 = build_snapshot(&cfgs).expect("snapshot 1");
        let s2 = build_snapshot(&cfgs).expect("snapshot 2");

        assert_eq!(
            hash_canonical(&s1),
            hash_canonical(&s2),
            "two snapshot calls over the same fixture must hash identically",
        );
    }

    // #586 — `markdown.features` must thread into the snapshot pipeline. The
    // compiled JSX `content_hash` is baked into each entry's
    // `module_specifier`, so enabling a feature that changes the rendered
    // output (mermaid) must change that hash. This is the snapshot-side
    // counterpart to `bundler_default_plugins`'s features test in `zfb-build`;
    // both feed the SAME constructor, so matching dispatch keeps the snapshot ↔
    // bundler `content_hash` byte-identical.
    #[test]
    fn snapshot_threads_markdown_features_into_content_hash() {
        let tmp = TmpDir::new("md-features");
        // A mermaid fence is only transformed when `features.mermaid` is on.
        tmp.write(
            "docs/diagram.mdx",
            "---\ntitle: \"Diagram\"\n---\n\n```mermaid\ngraph TD; A-->B;\n```\n",
        );
        let collection = || CollectionConfig::new("docs", tmp.path.join("docs"));

        // Default (no features) → mermaid OFF.
        let off = build_snapshot_with_config(&[collection()], &PipelineSpec::default())
            .expect("snapshot (features off)");
        // `features.mermaid: true` → mermaid ON.
        let on_cfg = PipelineSpec {
            features: Some(zfb_md_extras::MarkdownFeaturesConfig {
                mermaid: Some(zfb_md_extras::FeatureToggle::Bool(true)),
                ..Default::default()
            }),
            ..Default::default()
        };
        let on =
            build_snapshot_with_config(&[collection()], &on_cfg).expect("snapshot (features on)");

        let spec_off = &off.collections.get("docs").expect("docs off")[0].module_specifier;
        let spec_on = &on.collections.get("docs").expect("docs on")[0].module_specifier;
        assert_ne!(
            spec_off, spec_on,
            "enabling features.mermaid must change the snapshot's content_hash \
             (proves markdown.features threads into the snapshot pipeline)",
        );
    }

    #[test]
    fn build_snapshot_is_deterministic_under_reversed_config_order() {
        let tmp = TmpDir::new("determinism-reorder");
        tmp.write("a/one.md", &md("One"));
        tmp.write("b/two.md", &md("Two"));

        let forward = vec![
            CollectionConfig::new("a", tmp.path.join("a")),
            CollectionConfig::new("b", tmp.path.join("b")),
        ];
        let reversed = vec![
            CollectionConfig::new("b", tmp.path.join("b")),
            CollectionConfig::new("a", tmp.path.join("a")),
        ];

        // BTreeMap sorts keys → the resulting snapshots are equivalent
        // regardless of the order configs were supplied in.
        assert_eq!(
            hash_canonical(&build_snapshot(&forward).unwrap()),
            hash_canonical(&build_snapshot(&reversed).unwrap()),
            "config order must not affect snapshot bytes",
        );
    }

    #[test]
    fn entries_within_collection_are_sorted_by_slug_ascending() {
        let tmp = TmpDir::new("sort");
        // Names chosen so that `rel_path` ordering and slug ordering
        // agree here (single-level dir), but the explicit slug sort
        // would still fire if the walker behaved differently.
        tmp.write("docs/zebra.md", &md("Z"));
        tmp.write("docs/apple.md", &md("A"));
        tmp.write("docs/mango.md", &md("M"));

        let snap = build_snapshot(&[CollectionConfig::new("docs", tmp.path.join("docs"))])
            .expect("snapshot ok");
        let docs = snap.collections.get("docs").expect("docs present");
        let slugs: Vec<&str> = docs.iter().map(|e| e.slug.as_str()).collect();
        assert_eq!(slugs, vec!["apple", "mango", "zebra"]);
    }

    #[test]
    fn missing_collection_root_yields_empty_vec_not_error() {
        // Documented contract: aligning with `walk_collection`'s lenient
        // treatment of a non-existent dir. This test pins the choice.
        let tmp = TmpDir::new("missing");
        let cfg = CollectionConfig::new("ghost", tmp.path.join("does-not-exist"));
        let snap = build_snapshot(&[cfg]).expect("missing root must not error");
        let ghost = snap.collections.get("ghost").expect("ghost key present");
        assert!(ghost.is_empty(), "missing root → empty collection");
    }

    #[test]
    #[cfg(feature = "compiler")]
    fn entry_snapshot_carries_frontmatter_body_and_specifier() {
        let tmp = TmpDir::new("shape");
        tmp.write("blog/post.md", &md("Hello"));
        tmp.write("blog/page.tsx", &tsx("Tsx"));

        let snap = build_snapshot(&[CollectionConfig::new("blog", tmp.path.join("blog"))])
            .expect("snapshot ok");
        let blog = snap.collections.get("blog").expect("blog present");
        assert_eq!(blog.len(), 2);

        let page = blog.iter().find(|e| e.slug == "page").expect("page entry");
        let post = blog.iter().find(|e| e.slug == "post").expect("post entry");

        // Frontmatter survives the round-trip as JSON.
        assert_eq!(post.frontmatter["title"].as_str(), Some("Hello"));
        assert_eq!(page.frontmatter["title"].as_str(), Some("Tsx"));

        // Markdown bodies are preserved; TSX bodies are empty.
        assert!(post.body.contains("body for Hello"));
        assert!(page.body.is_empty(), "tsx entries have empty body");

        // Module specifiers reflect the file kind.
        assert!(
            post.module_specifier.starts_with("mdx://"),
            "got {}",
            post.module_specifier,
        );
        assert!(
            page.module_specifier.starts_with("tsx://"),
            "got {}",
            page.module_specifier,
        );

        // rel_path is forward-slash normalised even on Windows.
        assert_eq!(post.rel_path, "post.md");
        assert_eq!(page.rel_path, "page.tsx");
    }

    #[test]
    fn snapshot_serde_roundtrip_preserves_shape() {
        let tmp = TmpDir::new("roundtrip");
        tmp.write("blog/x.md", &md("X"));

        let snap = build_snapshot(&[CollectionConfig::new("blog", tmp.path.join("blog"))])
            .expect("snapshot ok");

        let json = serde_json::to_string(&snap).expect("serialize");
        let back: ContentSnapshot = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(hash_canonical(&snap), hash_canonical(&back));
    }

    #[test]
    fn malformed_collection_surfaces_bridge_error_with_collection_name() {
        let tmp = TmpDir::new("error");
        tmp.write("blog/bad.md", "---\ntitle: [unclosed\n---\nbody\n");
        let cfg = CollectionConfig::new("blog", tmp.path.join("blog"));
        let err = build_snapshot(&[cfg]).expect_err("malformed YAML must fail");
        match err {
            BridgeError::Walk { collection, .. } => assert_eq!(collection, "blog"),
            other => panic!("expected BridgeError::Walk, got: {other:?}"),
        }
    }

    // #1392: `foo.md` and `foo.tsx` sitting side by side derive the same
    // slug ("foo") — the walker's extension-based slug derivation is
    // otherwise happy to admit both, and the pre-fix code silently
    // sorted them next to each other with no signal that `ctx.content.get`
    // would resolve to an arbitrary one of the two.
    #[test]
    #[cfg(feature = "compiler")]
    fn duplicate_slug_across_extensions_is_rejected() {
        let tmp = TmpDir::new("duplicate-slug");
        tmp.write("blog/foo.md", &md("Foo Md"));
        tmp.write("blog/foo.tsx", &tsx("Foo Tsx"));
        let cfg = CollectionConfig::new("blog", tmp.path.join("blog"));
        let err = build_snapshot(&[cfg]).expect_err("duplicate slug must fail");
        match err {
            BridgeError::DuplicateSlug {
                collection,
                slug,
                rel_path_a,
                rel_path_b,
            } => {
                assert_eq!(collection, "blog");
                assert_eq!(slug, "foo");
                let mut paths = [rel_path_a, rel_path_b];
                paths.sort();
                assert_eq!(paths, ["foo.md".to_string(), "foo.tsx".to_string()]);
            }
            other => panic!("expected BridgeError::DuplicateSlug, got: {other:?}"),
        }
    }

    #[test]
    fn get_collection_hit_returns_entry_slice() {
        let tmp = TmpDir::new("get-collection-hit");
        tmp.write("blog/post.md", &md("Hello"));
        let snap = build_snapshot(&[CollectionConfig::new("blog", tmp.path.join("blog"))])
            .expect("snapshot ok");

        let call_site = tmp.path.join("pages/index.tsx");
        let entries = snap
            .get_collection("blog", &call_site)
            .expect("blog collection must be found");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].slug, "post");
    }

    #[test]
    fn get_collection_miss_lists_sorted_available_names() {
        let tmp = TmpDir::new("get-collection-miss");
        tmp.write("blog/post.md", &md("Hello"));
        tmp.write("docs/intro.md", &md("Intro"));
        let snap = build_snapshot(&[
            CollectionConfig::new("blog", tmp.path.join("blog")),
            CollectionConfig::new("docs", tmp.path.join("docs")),
        ])
        .expect("snapshot ok");

        let call_site = tmp.path.join("pages/index.tsx");
        let err = snap
            .get_collection("doesnotexist", &call_site)
            .expect_err("unknown collection must error");
        match err {
            BridgeError::UnknownCollection {
                call_site: got_call_site,
                name,
                available,
            } => {
                assert_eq!(got_call_site, call_site);
                assert_eq!(name, "doesnotexist");
                // BTreeMap keys, already sorted ascending.
                assert_eq!(available, vec!["blog".to_string(), "docs".to_string()]);
            }
            other => panic!("expected BridgeError::UnknownCollection, got: {other:?}"),
        }
    }

    #[test]
    fn get_collection_miss_on_empty_snapshot_lists_no_names() {
        let snap = ContentSnapshot {
            collections: BTreeMap::new(),
        };
        let call_site = PathBuf::from("pages/index.tsx");
        let err = snap
            .get_collection("anything", &call_site)
            .expect_err("empty snapshot must error on any name");
        match err {
            BridgeError::UnknownCollection { available, .. } => {
                assert!(
                    available.is_empty(),
                    "expected no available collections, got: {available:?}"
                );
            }
            other => panic!("expected BridgeError::UnknownCollection, got: {other:?}"),
        }
    }

    #[test]
    fn debug_truthy_parser_accepts_only_documented_truthy_values() {
        // Documented truthy: `1`, `true` (case-insensitive, trim whitespace).
        for raw in ["1", " 1 ", "true", "TRUE", "True", "  true\n"] {
            assert!(parse_debug_truthy(raw), "{raw:?} should be truthy");
        }
        // Everything else is off — guards against accidental enabling
        // when a script sets `ZFB_DEBUG_SNAPSHOT=yes` or similar.
        for raw in ["", "0", "false", "no", "yes", "on", "off", "TRUE!"] {
            assert!(!parse_debug_truthy(raw), "{raw:?} should be falsy");
        }
    }

    #[test]
    fn snapshot_specifier_matches_bridge_hash_for_pipeline_transformed_entry() {
        // Regression guard for zfb #132: `build_snapshot` must drive
        // `walk_collection` through the same default `Pipeline` the
        // bundler uses, so the `module_specifier` baked into the
        // snapshot agrees byte-for-byte with the bridge map key the
        // bundler emits. Without the fix, `walk_collection` ran with
        // `pipeline = None` (pre-pipeline JSX, pre-pipeline hash) while
        // the bundler ran with `Some(&mut Pipeline::with_defaults())`
        // (post-pipeline JSX, post-pipeline hash). Any page whose body
        // the pipeline actually transformed — admonitions, mermaid,
        // syntect-highlighted fences, heading-links,
        // CJK-friendly emphasis — produced two divergent specifiers,
        // and the bundler's lookup by `snapshot.module_specifier` missed
        // → silent fallback render.
        //
        // We reproduce that hazard with the cheapest signal we have:
        // an `## Intro` heading. `HeadingLinksPlugin` (always on in
        // `with_defaults`) rewrites the heading to add a slug `id` and a
        // permalink anchor, so the post-pipeline JSX (and therefore its
        // `content_hash`) differs from the pre-pipeline JSX. Asserting that
        // the snapshot's hash component matches the hash an independent
        // `compile_mdx_to_jsx_module_cached(... Some(&mut Pipeline::with_defaults()))`
        // call produces is the explicit "snapshot hash matches bridge
        // hash" guarantee.
        use crate::mdx_jsx_emit::{compile_mdx_to_jsx_module_cached, parse_mdx_specifier};

        let tmp = TmpDir::new("snapshot-pipeline-hash");
        // A heading is a canonical pipeline-transformable signal — without
        // the default pipeline it survives as a bare `<h2>`; with it, the
        // `HeadingLinksPlugin` injects a slug `id` and anchor.
        let mdx = "---\ntitle: \"Heading\"\n---\n\n## Intro\n\nhi\n";
        let path = tmp.write("docs/admon.mdx", mdx);

        let snap = build_snapshot(&[CollectionConfig::new("docs", tmp.path.join("docs"))])
            .expect("build_snapshot must succeed");
        let docs = snap
            .collections
            .get("docs")
            .expect("docs collection present");
        let entry = docs
            .iter()
            .find(|e| e.slug == "admon")
            .expect("admon entry");

        // Independently compile the same body through the same default
        // pipeline the bundler uses, then compare hash components.
        let body = "\n## Intro\n\nhi\n"; // post-frontmatter body, mirrors `walk_collection`'s split.
        let mut pipeline = Pipeline::with_defaults();
        let compiled = compile_mdx_to_jsx_module_cached(body, &path, None, Some(&mut pipeline))
            .expect("independent compile must succeed");

        let snap_spec = parse_mdx_specifier(&entry.module_specifier)
            .expect("snapshot specifier parses as `mdx://...#hash`");
        let bridge_spec = parse_mdx_specifier(&compiled.specifier)
            .expect("bundler-style specifier parses as `mdx://...#hash`");

        assert_eq!(
            snap_spec.content_hash, bridge_spec.content_hash,
            "snapshot module_specifier hash ({snap}) must equal the bundler's bridge key hash ({bridge}); a divergence here is the zfb #132 regression — the snapshot path is walking with `pipeline = None` while the bundler walks with `Some(&mut Pipeline::with_defaults())`, so transformed pages render the raw-markdown fallback",
            snap = snap_spec.content_hash,
            bridge = bridge_spec.content_hash,
        );
        // Sanity: collection + slug also agree.
        assert_eq!(snap_spec.collection, bridge_spec.collection);
        assert_eq!(snap_spec.slug, bridge_spec.slug);
    }

    #[test]
    fn pipeline_state_does_not_leak_across_collections() {
        // Companion guard for the per-collection pipeline shape:
        // `HeadingLinksPlugin` carries a `seen: HashMap<String, usize>`
        // slug-dedupe counter on the pipeline instance. If
        // `build_snapshot` reused one `Pipeline::with_defaults()` across
        // every collection in the for-loop, a heading like `## Intro`
        // in collection B would emit `id="intro-1"` after collection A
        // already consumed `intro` — and the snapshot bytes for B would
        // depend on which other collections were configured alongside
        // it. The bundler dodges this by hoisting one pipeline per
        // `materialise_*` call (one per collection), and `build_snapshot`
        // mirrors that shape for the same reason.
        //
        // We assert the contract by building the snapshot for two
        // single-collection configs in isolation, then for the same two
        // collections together, and proving the per-collection slice of
        // the combined snapshot matches the isolated build byte-for-byte.
        let tmp = TmpDir::new("collection-isolation");
        // Both files have the same heading text — without per-collection
        // pipelines the second one walked would slug to `intro-1`.
        let mdx_with_h2 = "---\ntitle: \"X\"\n---\n\n## Intro\n\nbody\n";
        tmp.write("a/page.mdx", mdx_with_h2);
        tmp.write("b/page.mdx", mdx_with_h2);

        let cfg_a = CollectionConfig::new("a", tmp.path.join("a"));
        let cfg_b = CollectionConfig::new("b", tmp.path.join("b"));

        let solo_a = build_snapshot(std::slice::from_ref(&cfg_a)).expect("solo a");
        let solo_b = build_snapshot(std::slice::from_ref(&cfg_b)).expect("solo b");
        let combined = build_snapshot(&[cfg_a, cfg_b]).expect("combined");

        let combined_a = combined.collections.get("a").expect("combined a");
        let combined_b = combined.collections.get("b").expect("combined b");
        let solo_a_entries = solo_a.collections.get("a").expect("solo a entries");
        let solo_b_entries = solo_b.collections.get("b").expect("solo b entries");

        assert_eq!(
            combined_a[0].module_specifier, solo_a_entries[0].module_specifier,
            "collection a's specifier must not depend on whether collection b is also configured (heading-link state leak)",
        );
        assert_eq!(
            combined_b[0].module_specifier, solo_b_entries[0].module_specifier,
            "collection b's specifier must not depend on whether collection a is also configured (heading-link state leak)",
        );
    }

    #[test]
    fn nested_directories_use_slash_separator_in_rel_path() {
        let tmp = TmpDir::new("nested");
        tmp.write("docs/guides/intro.md", &md("Intro"));

        let snap = build_snapshot(&[CollectionConfig::new("docs", tmp.path.join("docs"))])
            .expect("snapshot ok");
        let docs = snap.collections.get("docs").expect("docs present");
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].rel_path, "guides/intro.md");
    }

    /// Sub-issue #61 land-mine guard: GFM resolved-constructs threaded
    /// through `PipelineSpec` must produce the same JSX
    /// `content_hash` as an independent bundler-shaped compile that
    /// uses the same constructs. Diverging here is exactly the
    /// `<pre data-zfb-content-fallback>` failure mode the docstring at
    /// `build_snapshot_with_config`'s docstring warns about.
    ///
    /// We exercise BOTH endpoints of the new config surface:
    /// `gfm: false` (every GFM construct off — strikethrough should
    /// pass through as raw `~~` text) and `gfm: true` (every GFM
    /// construct on — strikethrough emits `<del>` and divides the
    /// `content_hash` from the all-off path).
    #[test]
    fn snapshot_specifier_matches_bridge_hash_under_explicit_gfm_choice() {
        use crate::mdx_jsx_emit::{compile_mdx_to_jsx_module_cached, parse_mdx_specifier};
        use crate::pipeline::ResolvedGfmConstructs;

        let mdx = "---\ntitle: \"Strike\"\n---\n\nplain ~~gone~~ here\n";
        let body = "\nplain ~~gone~~ here\n";

        for (label, resolved) in [
            ("ALL_OFF", ResolvedGfmConstructs::ALL_OFF),
            ("ALL_ON", ResolvedGfmConstructs::ALL_ON),
        ] {
            let tmp = TmpDir::new(&format!("snapshot-gfm-parity-{}", label.to_lowercase()));
            let path = tmp.write("docs/strike.mdx", mdx);

            let cfg = CollectionConfig::new("docs", tmp.path.join("docs"));
            let snap = build_snapshot_with_config(
                &[cfg],
                &PipelineSpec {
                    gfm_constructs: resolved,
                    ..Default::default()
                },
            )
            .expect("snapshot must succeed");
            let entry = snap
                .collections
                .get("docs")
                .expect("docs collection")
                .iter()
                .find(|e| e.slug == "strike")
                .expect("strike entry");

            // Independent bundler-shaped compile with the same
            // constructs. Hash must agree byte-for-byte.
            let mut pipeline =
                crate::pipeline::Pipeline::with_defaults_and_theme_and_gfm(None, resolved);
            let compiled = compile_mdx_to_jsx_module_cached(body, &path, None, Some(&mut pipeline))
                .expect("bundler-style compile must succeed");

            let snap_spec =
                parse_mdx_specifier(&entry.module_specifier).expect("snapshot specifier parses");
            let bridge_spec =
                parse_mdx_specifier(&compiled.specifier).expect("bundler specifier parses");

            assert_eq!(
                snap_spec.content_hash,
                bridge_spec.content_hash,
                "snapshot ↔ bundler hash divergence under gfm={label}: \
                 snapshot={snap}, bundler={bridge} — this is the \
                 sub-#61 / zfb#132 hazard (see `build_snapshot_with_config`)",
                snap = snap_spec.content_hash,
                bridge = bridge_spec.content_hash,
            );
            // Sanity — neither output should carry the fallback marker
            // (the `<pre data-zfb-content-fallback>` shape is emitted
            // by the bundler entry-module shim, not the compiled JSX
            // itself; the proxy here is "compiled JSX agrees on both
            // sides", which is the input the shim sees).
            assert!(
                !compiled.jsx_source.contains("zfb-content-fallback"),
                "unexpected fallback marker in compiled JSX under gfm={label}"
            );
        }
    }

    /// zfb#2397's parity guard: a page whose transcluded content contains
    /// math must hash identically on the snapshot side and on an
    /// independent bundler-shaped compile.
    ///
    /// Making the secondary parse sites path-aware means the constructs
    /// they use now depend on which emit path is running. Both consumers
    /// here run the JSX-emit path, so they must agree — a divergence would
    /// be the `<pre data-zfb-content-fallback>` land mine
    /// [`build_snapshot_with_config`] warns about, arriving through a new
    /// door.
    ///
    /// Structurally the two sides cannot disagree, because
    /// `PipelineSpec::build_pipeline` is the single construction path both
    /// use; this test pins that rather than assuming it. It also asserts
    /// the compiled JSX really contains the safe math shape, so it can
    /// never pass vacuously by both sides failing to transclude at all.
    #[test]
    fn snapshot_specifier_matches_bridge_hash_for_a_transcluded_math_page() {
        use crate::mdx_jsx_emit::{compile_mdx_to_jsx_module_cached, parse_mdx_specifier};

        let tmp = TmpDir::new("snapshot-transcluded-math");
        // The snippet lives OUTSIDE the collection root so the walker does
        // not also pick it up as an entry of its own.
        tmp.write("shared/snippet.md", "$$\n\\int_{-\\infty}^{\\infty}\n$$\n");
        let mdx = "---\ntitle: \"Math\"\n---\n\n:::include{file=\"../shared/snippet.md\"}\n";
        let body = "\n:::include{file=\"../shared/snippet.md\"}\n";
        let path = tmp.write("docs/math.mdx", mdx);

        let spec = PipelineSpec {
            features: Some(zfb_md_extras::MarkdownFeaturesConfig {
                transclude: Some(zfb_md_extras::TranscludeConfig::default()),
                ..Default::default()
            }),
            build_context_roots: Some((tmp.path.clone(), tmp.path.join("public"))),
            ..Default::default()
        };

        let snap = build_snapshot_with_config(
            &[CollectionConfig::new("docs", tmp.path.join("docs"))],
            &spec,
        )
        .expect("snapshot must succeed");
        let entry = snap
            .collections
            .get("docs")
            .expect("docs collection")
            .iter()
            .find(|e| e.slug == "math")
            .expect("math entry");

        let mut pipeline = spec
            .build_pipeline()
            .expect("bundler-shaped pipeline builds");
        let compiled = compile_mdx_to_jsx_module_cached(body, &path, None, Some(&mut pipeline))
            .expect("bundler-style compile must succeed");

        assert!(
            compiled.jsx_source.contains("language-math math-display"),
            "the transcluded math must actually reach the emitted JSX — \
             otherwise this test would pin agreement on two empty results:\n{}",
            compiled.jsx_source,
        );
        assert!(
            !compiled.jsx_source.contains("{-\\infty}"),
            "raw LaTeX leaked into a JSX expression container:\n{}",
            compiled.jsx_source,
        );

        let snap_spec =
            parse_mdx_specifier(&entry.module_specifier).expect("snapshot specifier parses");
        let bridge_spec =
            parse_mdx_specifier(&compiled.specifier).expect("bundler specifier parses");
        assert_eq!(
            snap_spec.content_hash,
            bridge_spec.content_hash,
            "snapshot ↔ bundler hash divergence for a transcluded-math page: \
             snapshot={snap}, bundler={bridge}",
            snap = snap_spec.content_hash,
            bridge = bridge_spec.content_hash,
        );
    }

    // ── render-artifact metadata channel (#2423) ────────────────────────

    /// The CRITICAL flag-off invariant: with the feature off, the
    /// serialized snapshot is byte-identical to the pre-#2423 shape.
    ///
    /// Asserted against the entry's exact serialized bytes rather than
    /// just "the new key is absent": key set AND order both have to hold,
    /// which is what `skip_serializing_if` buys and what a later `Option`
    /// field added without it would break.
    #[test]
    fn flag_off_snapshot_serialization_carries_no_new_bytes() {
        let tmp = TmpDir::new("render-meta-off");
        tmp.write("docs/intro.md", "---\ntitle: \"Intro\"\n---\n\n## Alpha\n");
        let cfgs = [CollectionConfig::new("docs", tmp.path.join("docs"))];

        let default_call = build_snapshot(&cfgs).expect("default snapshot");
        let explicit_off = build_snapshot_with_options(
            &cfgs,
            &PipelineSpec::default(),
            SnapshotOptions::default(),
        )
        .expect("explicit-off snapshot");

        let json = serde_json::to_string(&default_call).expect("serialize");
        assert!(
            !json.contains("render_metadata"),
            "flag-off serialization must not mention the opt-in field: {json}"
        );
        // Exact bytes for one entry — key set AND order, not just
        // "render_metadata is absent". Only the JSX hash varies, so it is
        // interpolated from the entry itself.
        let entry = &default_call.collections["docs"][0];
        let expected = format!(
            concat!(
                r#"{{"slug":"intro","frontmatter":{{"title":"Intro"}},"#,
                r#""body":"\n## Alpha\n","module_specifier":{spec},"rel_path":"intro.md"}}"#
            ),
            spec = serde_json::to_string(&entry.module_specifier).expect("specifier serializes"),
        );
        assert_eq!(
            serde_json::to_string(entry).expect("entry serializes"),
            expected,
            "flag-off entry bytes drifted from the pre-#2423 contract",
        );

        assert_eq!(
            hash_canonical(&default_call),
            hash_canonical(&explicit_off),
            "the zero-arg entry point and an explicitly-off options struct \
             must produce identical bytes",
        );
        assert!(
            default_call.collections["docs"][0]
                .render_metadata
                .is_none(),
            "flag off must leave the field unpopulated, not merely unserialized",
        );
    }

    /// #5327: zfb 10.1.0 failed the whole snapshot on one half-written
    /// entry. With the dev gate, an entry that never parsed is left out and
    /// the others are served; one that parsed before still fails it.
    #[test]
    fn a_gate_leaves_a_never_parsed_entry_out_of_the_snapshot() {
        let tmp = TmpDir::new("entry-gate");
        tmp.write("posts/a.md", &md("A"));
        let half = tmp.write("posts/half.md", "---\ntitle: Half\n\nno closing\n");
        let cfg = [CollectionConfig::new("posts", tmp.path.join("posts"))];
        let gate: &'static crate::entry_gate::EntryGate =
            Box::leak(Box::new(crate::entry_gate::EntryGate::new()));
        let options = SnapshotOptions {
            entry_gate: Some(gate),
            ..Default::default()
        };
        assert!(build_snapshot(&cfg).is_err(), "no gate: as before");
        let snap = build_snapshot_with_options(&cfg, &PipelineSpec::default(), options).unwrap();
        let slugs: Vec<_> = snap.collections["posts"]
            .iter()
            .map(|e| e.slug.as_str())
            .collect();
        assert_eq!(slugs, ["a"]);
        assert_eq!(gate.left_out(), [half]);

        tmp.write("posts/a.md", "---\ntitle: A\n\nsaving\n");
        assert!(build_snapshot_with_options(&cfg, &PipelineSpec::default(), options).is_err());
    }

    /// #5327 review: two collections over one folder (different filters)
    /// and nested collection roots each walk part of the other's files.
    /// Neither may forget the other's records: a left-out entry is reported
    /// once, and an entry that was read still fails the walk once broken.
    #[test]
    fn collections_that_share_or_nest_a_folder_keep_each_others_records() {
        let tmp = TmpDir::new("entry-gate-shared");
        tmp.write("content/posts/a.md", &md("A"));
        tmp.write("content/posts/half.md", "---\ntitle: Half\n\nno closing\n");
        tmp.write("content/notes.md", &md("Notes"));
        let root = tmp.path.join("content");
        let posts = root.join("posts");
        let filtered = |name: &str, include: &str| {
            let mut cfg = CollectionConfig::new(name, posts.clone());
            cfg.include = Some(vec![include.to_string()]);
            cfg
        };
        let shared = [filtered("first", "a.md"), filtered("second", "half.md")];
        let nested = [
            CollectionConfig::new("all", root.clone()),
            CollectionConfig::new("posts", posts.clone()),
        ];
        for cfg in [&shared[..], &nested[..]] {
            let gate: &'static crate::entry_gate::EntryGate =
                Box::leak(Box::new(crate::entry_gate::EntryGate::new()));
            let options = SnapshotOptions {
                entry_gate: Some(gate),
                ..Default::default()
            };
            let sink = zfb_types::build_diagnostic_sink::BuildDiagnosticSink::default();
            zfb_types::build_diagnostic_sink::with_sink(&sink, || {
                for _ in 0..2 {
                    build_snapshot_with_options(cfg, &PipelineSpec::default(), options).unwrap();
                    crate::content_index::build_content_index_with_gate(cfg, Some(gate)).unwrap();
                }
            });
            assert_eq!(sink.snapshot_sorted().len(), 1, "{cfg:?}");
            tmp.write("content/posts/a.md", "---\ntitle: A\n\nsaving\n");
            assert!(
                build_snapshot_with_options(cfg, &PipelineSpec::default(), options).is_err(),
                "{cfg:?}"
            );
            assert!(
                crate::content_index::build_content_index_with_gate(cfg, Some(gate)).is_err(),
                "{cfg:?}"
            );
            tmp.write("content/posts/a.md", &md("A"));
        }
    }

    /// #5327: the snapshot and the content index walk the same files; one
    /// left-out entry is reported once between them.
    #[test]
    fn the_snapshot_and_the_index_report_a_left_out_entry_once() {
        let tmp = TmpDir::new("entry-gate-once");
        tmp.write("posts/a.md", &md("A"));
        tmp.write("posts/half.md", "---\ntitle: Half\n\nno closing\n");
        let cfg = [CollectionConfig::new("posts", tmp.path.join("posts"))];
        let gate: &'static crate::entry_gate::EntryGate =
            Box::leak(Box::new(crate::entry_gate::EntryGate::new()));
        let options = SnapshotOptions {
            entry_gate: Some(gate),
            ..Default::default()
        };
        let sink = zfb_types::build_diagnostic_sink::BuildDiagnosticSink::default();
        zfb_types::build_diagnostic_sink::with_sink(&sink, || {
            for _ in 0..2 {
                build_snapshot_with_options(&cfg, &PipelineSpec::default(), options).unwrap();
                crate::content_index::build_content_index_with_gate(&cfg, Some(gate)).unwrap();
            }
        });
        assert_eq!(sink.snapshot_sorted().len(), 1);
    }

    /// Flag on: every markdown entry carries `{ headings, source_digest }`,
    /// resolvable by region id in both specifier spellings.
    #[test]
    #[cfg(feature = "compiler")]
    fn flag_on_attaches_headings_and_raw_source_digest_per_markdown_entry() {
        let tmp = TmpDir::new("render-meta-on");
        // CRLF terminators + frontmatter: the digest must cover both.
        let raw = "---\r\ntitle: \"Intro\"\r\n---\r\n\r\n## Alpha\r\n\r\n### Beta\r\n";
        tmp.write("docs/intro.md", raw);
        tmp.write("docs/page.tsx", &tsx("Page"));

        let snap = build_snapshot_with_options(
            &[CollectionConfig::new("docs", tmp.path.join("docs"))],
            &PipelineSpec::default(),
            SnapshotOptions {
                render_metadata: true,
                ..Default::default()
            },
        )
        .expect("snapshot");

        let docs = &snap.collections["docs"];
        let intro = docs.iter().find(|e| e.slug == "intro").expect("intro");
        let page = docs.iter().find(|e| e.slug == "page").expect("page");

        let meta = intro.render_metadata.as_ref().expect("markdown metadata");
        assert_eq!(
            meta.source_digest,
            crate::render_metadata::source_digest(raw.as_bytes()),
            "digest must cover the raw bytes, frontmatter and CRLF included",
        );
        assert_ne!(
            meta.source_digest,
            crate::render_metadata::source_digest(intro.body.as_bytes()),
            "digesting the stripped body would be a different value — proof \
             the digest is not taken at the compile seam",
        );
        assert_eq!(
            meta.headings
                .iter()
                .map(|h| (h.depth, h.slug.as_str(), h.text.as_str()))
                .collect::<Vec<_>>(),
            vec![(2, "alpha", "Alpha"), (3, "beta", "Beta")],
        );
        assert!(
            page.render_metadata.is_none(),
            "a .tsx entry is not a compiled markdown module — no region, no metadata",
        );

        // Resolvable by region id, hash-bearing and hash-less alike.
        assert_eq!(
            snap.render_metadata_for(&intro.module_specifier),
            Some(meta)
        );
        let no_hash = intro
            .module_specifier
            .split_once('#')
            .expect("specifier carries a hash")
            .0;
        assert_eq!(snap.render_metadata_for(no_hash), Some(meta));
        assert!(snap.render_metadata_for("mdx://docs/missing").is_none());
    }

    /// A hash-less region id that addresses two different entries must
    /// resolve to NEITHER — writing one region's headings into another
    /// region's artifact is worse than emitting no artifact.
    ///
    /// The collision is reachable because a specifier's `<collection>`
    /// segment is the file's PARENT DIRECTORY name, not the configured
    /// collection name: `guides/intro.md` under collection `docs` and
    /// `guides/intro.md` under collection `notes` both mint
    /// `mdx://guides/intro`.
    #[test]
    fn ambiguous_hashless_region_id_fails_closed() {
        let tmp = TmpDir::new("render-meta-ambiguous");
        // Different bodies → different hashes, so the FULL specifiers stay
        // distinct and only the hash-less form collides.
        tmp.write("docs/guides/intro.md", &md("One"));
        tmp.write("notes/guides/intro.md", &md("Two"));

        let snap = build_snapshot_with_options(
            &[
                CollectionConfig::new("docs", tmp.path.join("docs")),
                CollectionConfig::new("notes", tmp.path.join("notes")),
            ],
            &PipelineSpec::default(),
            SnapshotOptions {
                render_metadata: true,
                ..Default::default()
            },
        )
        .expect("snapshot");

        let docs_spec = snap.collections["docs"][0].module_specifier.clone();
        let notes_spec = snap.collections["notes"][0].module_specifier.clone();
        assert_ne!(docs_spec, notes_spec, "full specifiers must stay distinct");
        assert_eq!(
            docs_spec.split_once('#').unwrap().0,
            notes_spec.split_once('#').unwrap().0,
            "the fixture must actually collide once the hash is dropped",
        );

        assert!(
            snap.render_metadata_for("mdx://guides/intro").is_none(),
            "an ambiguous hash-less id must fail closed",
        );
        // The hash-bearing spellings still resolve, each to its own entry.
        assert!(snap.render_metadata_for(&docs_spec).is_some());
        assert!(snap.render_metadata_for(&notes_spec).is_some());
        assert_ne!(
            snap.render_metadata_for(&docs_spec),
            snap.render_metadata_for(&notes_spec),
        );
    }

    #[test]
    fn snapshot_explicit_build_cache_is_populated_and_reused() {
        let tmp = TmpDir::new("explicit-build-cache");
        tmp.write("docs/intro.md", "## Build-owned heading\n");
        let cfgs = [CollectionConfig::new("docs", tmp.path.join("docs"))];
        let cache = crate::mdx_jsx_emit::MdxModuleCache::for_build();
        let other = crate::mdx_jsx_emit::MdxModuleCache::for_build();
        let options = SnapshotOptions {
            render_metadata: true,
            ..Default::default()
        };
        let first =
            build_snapshot_with_options_and_cache(&cfgs, &PipelineSpec::default(), options, &cache)
                .unwrap();
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.compile_count(), 1);
        assert!(other.is_empty());
        let second =
            build_snapshot_with_options_and_cache(&cfgs, &PipelineSpec::default(), options, &cache)
                .unwrap();
        assert_eq!(cache.len(), 1);
        assert_eq!(
            cache.compile_count(),
            1,
            "the second snapshot uses the compiled entry"
        );
        assert_eq!(
            cache.counter_snapshot(),
            crate::mdx_jsx_emit::CacheCounterSnapshot {
                compiles: 1,
                misses: 1,
                hits: 1,
                admissions: 1,
                capacity_clears: 0,
                explicit_clears: 0,
            }
        );
        assert_eq!(
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
    }

    /// The channel must survive an MDX compile-cache hit. Both walks here
    /// share `MdxModuleCache::process_global()` (what `build_snapshot`
    /// uses), so the second one is served from cache for every unchanged
    /// entry — and must still produce identical metadata.
    #[test]
    fn render_metadata_survives_a_cache_hit_rewalk() {
        let tmp = TmpDir::new("render-meta-cache-hit");
        tmp.write(
            "docs/intro.md",
            "---\ntitle: \"Intro\"\n---\n\n## Alpha\n\n## Alpha\n",
        );
        let cfgs = [CollectionConfig::new("docs", tmp.path.join("docs"))];
        let options = SnapshotOptions {
            render_metadata: true,
            ..Default::default()
        };

        let first = build_snapshot_with_options(&cfgs, &PipelineSpec::default(), options)
            .expect("first walk");
        let second = build_snapshot_with_options(&cfgs, &PipelineSpec::default(), options)
            .expect("second walk (compile cache warm)");

        let first_meta = first.collections["docs"][0]
            .render_metadata
            .as_ref()
            .expect("first metadata");
        let second_meta = second.collections["docs"][0]
            .render_metadata
            .as_ref()
            .expect("second metadata — the cache-hit walk must still resolve");
        assert_eq!(first_meta, second_meta);
        // Duplicate heading text: the `-1` dedup suffix proves the slugs
        // come from the compiler's SlugAllocator rather than a naive
        // re-slugify of the text on the consuming side.
        assert_eq!(
            second_meta
                .headings
                .iter()
                .map(|h| h.slug.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "alpha-1"],
        );
        assert_eq!(
            hash_canonical(&first),
            hash_canonical(&second),
            "flag-on snapshots must stay deterministic across walks too",
        );
    }

    /// Smoke check that the two extreme GFM choices produce *different*
    /// `content_hash` values for the same input — otherwise the parity
    /// assertion above could trivially pass when the resolve path is
    /// broken (everything would collapse to a single hash).
    #[test]
    fn snapshot_specifier_differs_between_gfm_on_and_off() {
        use crate::pipeline::ResolvedGfmConstructs;

        let mdx = "---\ntitle: \"Strike\"\n---\n\nplain ~~gone~~ here\n";

        let tmp = TmpDir::new("snapshot-gfm-distinct");
        tmp.write("docs/strike.mdx", mdx);
        let cfg = || CollectionConfig::new("docs", tmp.path.join("docs"));

        let off = build_snapshot_with_config(
            &[cfg()],
            &PipelineSpec {
                gfm_constructs: ResolvedGfmConstructs::ALL_OFF,
                ..Default::default()
            },
        )
        .expect("snapshot off");
        let on = build_snapshot_with_config(
            &[cfg()],
            &PipelineSpec {
                gfm_constructs: ResolvedGfmConstructs::ALL_ON,
                ..Default::default()
            },
        )
        .expect("snapshot on");

        let off_spec = off.collections["docs"][0].module_specifier.as_str();
        let on_spec = on.collections["docs"][0].module_specifier.as_str();
        assert_ne!(
            off_spec, on_spec,
            "snapshot specifier MUST differ between gfm=on and gfm=off — \
             otherwise the resolve_constructs path is not actually \
             threading through to the parser"
        );
    }

    /// #5361 perf-5: the parallel warm-up only fills the compile cache, so
    /// what the snapshot and a later bundler-style walk report must be the
    /// same bytes with one worker and with four. Level: the walk's real
    /// output (snapshot JSON, entries, drained diagnostics), because the
    /// warm-up is invisible there by design and a string compare of code
    /// would not show a cache entry compiled under the wrong per-file state.
    mod parallel_warm_up_5361 {
        use super::*;
        use crate::collection::{walk_collection_with_cache_filter_and_options, CollectionFilter};
        use crate::compile_warm_up::WarmUp;
        use crate::mdx_jsx_emit::MdxModuleCache;
        use std::collections::HashMap;
        use std::sync::atomic::Ordering;

        const PAGES: usize = 80;

        fn page(i: usize) -> String {
            format!(
                "---\ntitle: \"Page {i}\"\n---\n\n## Intro\n\nSee [next](./page-{next}.md) \
                 and [gone](./missing-{i}.md).\n\n## Intro\n\n<Note client:load>n {i}</Note>\n",
                next = (i + 1) % PAGES
            )
        }

        fn write_corpus(tmp: &TmpDir) -> HashMap<PathBuf, String> {
            let mut map = HashMap::new();
            for i in 0..PAGES {
                let rel = format!("docs/page-{i}.md");
                let path = tmp.write(&rel, &page(i));
                map.insert(path, format!("/docs/page-{i}/"));
            }
            // One page far larger than the rest, like docs' biggest page.
            let mut big = String::from("---\ntitle: \"Big\"\n---\n\n");
            for i in 0..4_000 {
                big.push_str(&format!(
                    "## Section\n\nParagraph {i} with `code` and *em*.\n\n"
                ));
            }
            tmp.write("docs/big.mdx", &big);
            map
        }

        fn spec(map: HashMap<PathBuf, String>) -> PipelineSpec {
            PipelineSpec {
                strip_md_ext: true,
                resolve_source_map: Some(map),
                ..Default::default()
            }
        }

        /// Snapshot JSON, then the compiled JSX and diagnostics a
        /// bundler-style walk gets from the same cache, and the warm-up
        /// workers that ran.
        fn run(
            cfgs: &[CollectionConfig],
            spec: &PipelineSpec,
            cache: &MdxModuleCache,
            workers: usize,
        ) -> (Result<String, String>, String, usize) {
            let warm = WarmUp {
                spec,
                max_workers: workers,
            };
            let snap = build_snapshot_warmed(cfgs, spec, SnapshotOptions::default(), cache, warm)
                .map(|s| serde_json::to_string(&s).unwrap())
                .map_err(|e| e.to_string());
            let mut diagnostics = String::new();
            if snap.is_ok() {
                for cfg in cfgs {
                    let mut pipeline = spec.build_pipeline().unwrap();
                    let entries =
                        walk_collection_with_cache_filter_and_options::<UntypedFrontmatter>(
                            &cfg.root,
                            Some(cache),
                            Some(&mut pipeline),
                            &CollectionFilter::none(),
                            WalkOptions::default(),
                        )
                        .unwrap();
                    for entry in entries {
                        diagnostics.push_str(&entry.compiled_jsx_source);
                    }
                    diagnostics.push_str(&format!(
                        "{:?}\n{:?}\n",
                        pipeline.take_markdown_diagnostics(),
                        pipeline.take_broken_links()
                    ));
                }
            }
            (
                snap,
                diagnostics,
                cache.warm_workers.load(Ordering::Relaxed),
            )
        }

        #[test]
        fn one_and_four_workers_give_the_same_bytes_5361() {
            let tmp = TmpDir::new("warm-parity");
            let spec = spec(write_corpus(&tmp));
            let cfgs = [CollectionConfig::new("docs", tmp.path.join("docs"))];

            let serial = MdxModuleCache::for_build();
            let (snap1, diag1, workers1) = run(&cfgs, &spec, &serial, 1);
            let parallel = MdxModuleCache::for_build();
            let (snap4, diag4, workers4) = run(&cfgs, &spec, &parallel, 4);

            assert_eq!(workers1, 0);
            assert_eq!(workers4, 4, "the warm-up must actually run");
            // Each page compiled once in both runs: the serial walk found
            // every warmed entry under the key it looks up.
            assert_eq!(serial.compile_count(), PAGES + 1);
            assert_eq!(parallel.compile_count(), PAGES + 1);
            let snap1 = snap1.unwrap();
            assert_eq!(snap1, snap4.unwrap());
            assert!(diag1.contains("intro-1"), "slug collision exercised");
            assert!(
                diag1.contains("missing-3"),
                "broken links exercised: {diag1}"
            );
            assert!(
                diag1.contains("client:load"),
                "markdown diagnostics exercised"
            );
            assert_eq!(diag1, diag4);
        }

        #[test]
        fn several_broken_files_fail_in_the_same_order_and_words_5361() {
            let tmp = TmpDir::new("warm-errors");
            let spec = spec(write_corpus(&tmp));
            tmp.write(
                "docs/page-7.md",
                "---\ntitle: \"Seven\"\n---\n\n<div>\n\nopen\n",
            );
            tmp.write("docs/page-41.md", "---\ntitle: [\n---\n\nbad frontmatter\n");
            tmp.write("docs/page-63.md", "---\ntitle: \"Sixty\"\n---\n\n{1 +}\n");
            tmp.write(
                "docs/big.mdx",
                "---\ntitle: \"Big\"\n---\n\n<Unclosed>\n\ntext\n",
            );
            let cfgs = [CollectionConfig::new("docs", tmp.path.join("docs"))];

            let (err1, _, _) = run(&cfgs, &spec, &MdxModuleCache::for_build(), 1);
            let parallel = MdxModuleCache::for_build();
            let (err4, _, workers4) = run(&cfgs, &spec, &parallel, 4);

            assert_eq!(workers4, 4);
            let err1 = err1.unwrap_err();
            assert_eq!(err1, err4.unwrap_err());
            let order: Vec<usize> = ["big.mdx", "page-41.md", "page-63.md", "page-7.md"]
                .iter()
                .map(|name| {
                    err1.find(name)
                        .unwrap_or_else(|| panic!("{name} in {err1}"))
                })
                .collect();
            assert!(order.windows(2).all(|w| w[0] < w[1]), "{err1}");
        }

        #[test]
        fn a_full_build_cache_stops_the_warm_up_5361() {
            let tmp = TmpDir::new("warm-full");
            let spec = spec(write_corpus(&tmp));
            let cfgs = [CollectionConfig::new("docs", tmp.path.join("docs"))];
            // Room for a handful of pages, not for the big one or all 80.
            let bytes = 64 * 1024;
            let serial = MdxModuleCache::for_build_with_bytes(bytes);
            let (snap1, diag1, _) = run(&cfgs, &spec, &serial, 1);
            let parallel = MdxModuleCache::for_build_with_bytes(bytes);
            let (snap4, diag4, workers4) = run(&cfgs, &spec, &parallel, 4);

            assert_eq!(workers4, 4);
            assert_eq!(snap1.unwrap(), snap4.unwrap());
            assert_eq!(diag1, diag4);
            assert!(serial.compile_count() > PAGES + 1, "the cap was reached");
            // Once the cache declined an entry, each worker stopped after at
            // most the compile it was already running.
            assert!(
                parallel.compile_count() <= serial.compile_count() + 4,
                "{} vs {}",
                parallel.compile_count(),
                serial.compile_count()
            );
        }

        #[test]
        fn a_single_edit_after_a_warm_walk_starts_no_worker_5361() {
            let tmp = TmpDir::new("warm-one-edit");
            let spec = spec(write_corpus(&tmp));
            let cfgs = [CollectionConfig::new("docs", tmp.path.join("docs"))];
            let cache = MdxModuleCache::default();
            let (_, _, first) = run(&cfgs, &spec, &cache, 4);
            assert_eq!(first, 4);

            tmp.write("docs/page-12.md", &page(12).replace("n 12", "edited"));
            let (edited, diag, after) = run(&cfgs, &spec, &cache, 4);
            assert_eq!(after, first, "one changed file must take the serial path");

            let (fresh, fresh_diag, _) = run(&cfgs, &spec, &MdxModuleCache::default(), 1);
            assert_eq!(edited.unwrap(), fresh.unwrap());
            assert_eq!(diag, fresh_diag);
        }
    }
}
