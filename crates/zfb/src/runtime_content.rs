//! Native content sources served by the `zfb dev` host (#4900 / #4902).
//!
//! Pages read host-served collections through `createHostRuntimeProvider`,
//! which calls `globalThis.__zfbHost.content(op, payloadJson)`; this module
//! is the service behind that call. One process-wide [`ContentSources`]
//! dispatches by source name to a [`RuntimeContentService`] per source:
//!
//! - `"runtime"` — collections configured with `lifetime: "runtime"`. They
//!   support the static representation only: a document whose compiled
//!   module is not canonical static output fails with `prepare-failed`,
//!   because no bundle carries a per-document module at request time.
//! - `"dev"` — `zfb dev` serves the ordinary snapshot collections through
//!   the host too (#4902), so a body-only edit is re-prepared on demand
//!   instead of rebundling the SSR application. A document that needs
//!   executable output answers `{ "kind": "module" }`; the provider then
//!   loads the module the current bundle carries for it.
//!
//! Each service:
//!
//! - re-validates its source on every `open`. A cheap stat fingerprint
//!   (path, mtime, size) reuses the current generation when nothing changed;
//!   otherwise the metadata index is rebuilt and committed atomically as a
//!   new generation. A failed rebuild keeps serving the last good generation
//!   and only fails when there has never been one;
//! - addresses `prepare`/`source` by the revision the caller opened, so a
//!   view keeps reading the generation it captured. Retired generations
//!   (beyond a bounded table) answer `revision-retired`;
//! - prepares lazily, per entry, into a bounded per-generation cache.
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{json, Value};
use zfb_content::content_index::{build_content_index_with_gate, ContentIndex, EntryFormat};
use zfb_content::entry_gate::EntryGate;
use zfb_content::plugins::util::source_map::{
    build_docs_source_map, CollectionRoute, DocsSourceMapOptions,
};
use zfb_content::{CollectionConfig, PipelineSpec};
use zfb_render::content_host::{self, ContentHostError, ContentHostService};

/// Generations kept addressable for views that are still rendering.
pub(crate) const RETAINED_GENERATIONS: usize = 8;

/// Prepared documents cached per generation (FIFO eviction). An evicted
/// entry is simply prepared again on its next request.
pub(crate) const PREPARED_PER_GENERATION: usize = 256;

/// Source name of the `lifetime: "runtime"` collections.
pub(crate) const RUNTIME_SOURCE: &str = "runtime";
/// Source name `zfb dev` serves its snapshot collections under (#4902).
pub(crate) const DEV_SOURCE: &str = "dev";

type Fingerprint = Vec<(PathBuf, Option<SystemTime>, u64)>;
type EntryKey = (String, String);

/// Bounded FIFO map of prepared documents.
struct PreparedCache {
    limit: usize,
    map: HashMap<EntryKey, Value>,
    order: VecDeque<EntryKey>,
}

impl PreparedCache {
    fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, key: &EntryKey) -> Option<Value> {
        self.map.get(key).cloned()
    }

    fn insert(&mut self, key: EntryKey, value: Value) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }
        while self.map.len() > self.limit {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
    }
}

/// One committed, immutable generation of a source's metadata.
pub(crate) struct Generation {
    /// Served revision: the index digest plus a per-service serial, so an
    /// explicit invalidation can commit a fresh generation for unchanged
    /// metadata.
    revision: String,
    index: ContentIndex,
    roots: BTreeMap<String, PathBuf>,
    /// `roots`, canonicalized once, for matching watcher paths that arrive
    /// through a symlink or a `..` (out-of-root) spelling.
    canonical_roots: BTreeMap<String, PathBuf>,
    /// The compile spec for this generation, with the resolve-links map
    /// derived from the files present when it was committed (the bundler
    /// derives the same map per bundle).
    pipeline: PipelineSpec,
    prepared: Mutex<PreparedCache>,
}

impl Generation {
    /// Digest over the generation's metadata and sources, independent of the
    /// per-service serial.
    pub(crate) fn content_revision(&self) -> &str {
        &self.index.revision
    }

    /// Metadata without digests: what `paths()` and navigation can observe.
    fn metadata(&self) -> Value {
        let mut value = serde_json::to_value(&self.index.collections).unwrap_or(Value::Null);
        if let Value::Object(collections) = &mut value {
            for entries in collections.values_mut() {
                if let Value::Array(entries) = entries {
                    for entry in entries {
                        if let Value::Object(fields) = entry {
                            fields.remove("digest");
                        }
                    }
                }
            }
        }
        value
    }

    /// `(collection, id)` of the entry stored at absolute `path`, matched
    /// lexically and then canonically.
    fn entry_at(&self, path: &Path) -> Option<EntryKey> {
        let canonical = std::fs::canonicalize(path).ok();
        let candidates = [
            (path, &self.roots),
            (canonical.as_deref().unwrap_or(path), &self.canonical_roots),
        ];
        for (path, roots) in candidates {
            for (collection, root) in roots {
                let Ok(rel) = path.strip_prefix(root) else {
                    continue;
                };
                let rel = rel.to_string_lossy().replace('\\', "/");
                if let Some(entry) = self
                    .index
                    .collections
                    .get(collection)
                    .and_then(|entries| entries.iter().find(|e| e.path == rel))
                {
                    return Some((collection.clone(), entry.id.clone()));
                }
            }
        }
        None
    }
}

#[derive(Default)]
struct State {
    fingerprint: Option<Fingerprint>,
    current: Option<Arc<Generation>>,
    /// Generations still addressable, oldest first, each with the
    /// [`content_host::LeaseTable::supersede`] epoch at which it stopped being current.
    retained: VecDeque<(Arc<Generation>, Option<u64>)>,
    serial: u64,
    force_new: bool,
    /// The published dev bundle's view of this source (#4902). Only the dev
    /// source uses it.
    baseline: Option<Baseline>,
    /// The error of the last failed refresh, while the source stays broken.
    failure: Option<String>,
    /// The failure already printed, so it is printed once until fixed.
    reported: Option<String>,
}

/// What the published dev bundle and route tables were computed against.
#[derive(Clone)]
pub(crate) struct Baseline {
    pub(crate) generation: Arc<Generation>,
    /// Whether the `paths()` evaluation behind the published route tables
    /// read document bodies (#5272). `None` when this commit kept the route
    /// tables of the previous baseline: the value is inherited, and with no
    /// previous baseline it is taken as `true`.
    pub(crate) paths_read_bodies: Option<bool>,
    /// Entries the bundle carries as executable modules.
    pub(crate) executable_entries: BTreeSet<EntryKey>,
    /// Canonical paths of every source module the bundle imports. A static
    /// entry imported directly (by an executable document or a page) is
    /// baked into the bundle and cannot be refreshed through the host.
    pub(crate) module_inputs: BTreeSet<PathBuf>,
}

/// A host-served content source.
pub struct RuntimeContentService {
    source: String,
    configs: Vec<CollectionConfig>,
    pipeline: PipelineSpec,
    /// Answer `{ "kind": "module" }` instead of `prepare-failed` for an entry
    /// that needs executable output (the dev snapshot source).
    executable_modules: bool,
    retained_limit: usize,
    prepared_limit: usize,
    /// `resolveMarkdownLinks` routes; the map is rebuilt per generation.
    resolve_links_routes: Option<Vec<CollectionRoute>>,
    state: Mutex<State>,
    compiles: AtomicU64,
    /// The `paths()` activity this service reports body reads to; the
    /// process-wide one outside unit tests.
    paths_activity: &'static PathsActivity,
    /// The lease table that says which retired generations a running JS
    /// call may still read; the JS host's process-wide one outside unit
    /// tests.
    leases: &'static content_host::LeaseTable,
    /// `zfb dev` (#5327): leave out entries that never parsed.
    entry_gate: Option<&'static EntryGate>,
}

#[derive(Deserialize)]
struct OpenPayload {
    source: String,
}

#[derive(Deserialize)]
struct EntryPayload {
    source: String,
    revision: String,
    collection: String,
    id: String,
}

impl RuntimeContentService {
    /// Build a static-only service for `configs` under `source`.
    #[must_use]
    pub fn new(source: &str, configs: Vec<CollectionConfig>, pipeline: PipelineSpec) -> Self {
        Self {
            source: source.to_string(),
            configs,
            pipeline,
            executable_modules: false,
            retained_limit: RETAINED_GENERATIONS,
            prepared_limit: PREPARED_PER_GENERATION,
            resolve_links_routes: None,
            state: Mutex::new(State::default()),
            compiles: AtomicU64::new(0),
            paths_activity: &PATHS_ACTIVITY,
            leases: content_host::js_calls(),
            entry_gate: None,
        }
    }

    /// Resolve relative Markdown links like the bundler does, from the
    /// `resolveMarkdownLinks` routes (`None` when the feature is off).
    #[must_use]
    pub fn with_resolve_links_routes(mut self, routes: Option<Vec<CollectionRoute>>) -> Self {
        self.resolve_links_routes = routes;
        self
    }

    /// Answer `{ "kind": "module" }` for executable entries (dev snapshot
    /// source, whose bundle carries their modules).
    #[must_use]
    pub fn with_executable_modules(mut self) -> Self {
        self.executable_modules = true;
        self
    }

    /// Leave out entries whose frontmatter has never parsed in this process
    /// instead of failing the source (`zfb dev`, #5327). An entry that
    /// parsed before still fails the refresh, so its last good generation
    /// keeps being served.
    #[must_use]
    pub fn with_entry_gate(mut self, gate: &'static EntryGate) -> Self {
        self.entry_gate = Some(gate);
        self
    }

    /// Override the generation table and per-generation prepared-cache
    /// bounds. `ZFB_DEV_CONTENT_RETAINED` sets the former for tests.
    #[must_use]
    pub fn with_limits(mut self, retained: usize, prepared: usize) -> Self {
        self.retained_limit = retained.max(1);
        self.prepared_limit = prepared.max(1);
        self
    }

    /// Number of document compilations (prepared-cache misses) served.
    #[must_use]
    pub fn compile_count(&self) -> u64 {
        self.compiles.load(Ordering::Relaxed)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn fingerprint(&self) -> Fingerprint {
        let mut out = Vec::new();
        for config in &self.configs {
            for entry in walkdir::WalkDir::new(&config.root)
                .follow_links(true)
                .into_iter()
                .filter_map(Result::ok)
            {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_file() {
                    out.push((entry.path().to_path_buf(), meta.modified().ok(), meta.len()));
                }
            }
        }
        out.sort();
        out
    }

    /// Validate the source and return the latest committed generation plus
    /// the refresh failure, when the rebuild failed and the last good
    /// generation is served instead.
    ///
    /// `report` prints a new failure. The dev tick passes `false`: it
    /// reports the same error itself as ZB024.
    fn refresh(&self, report: bool) -> Result<(Arc<Generation>, Option<String>), ContentHostError> {
        let fingerprint = self.fingerprint();
        let mut state = self.lock();
        let reuse = !state.force_new
            && state.fingerprint.as_ref() == Some(&fingerprint)
            && state.current.is_some();
        let mut failure = None;
        if !reuse {
            match build_content_index_with_gate(&self.configs, self.entry_gate) {
                Ok(index) => {
                    let unchanged = !state.force_new
                        && state
                            .current
                            .as_ref()
                            .is_some_and(|g| g.index.revision == index.revision);
                    if !unchanged {
                        state.serial += 1;
                        let roots: BTreeMap<String, PathBuf> = self
                            .configs
                            .iter()
                            .map(|c| (c.name.clone(), c.root.clone()))
                            .collect();
                        let canonical_roots = roots
                            .iter()
                            .map(|(name, root)| {
                                let canonical =
                                    std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                                (name.clone(), canonical)
                            })
                            .collect();
                        let mut pipeline = self.pipeline.clone();
                        pipeline.resolve_source_map =
                            self.resolve_links_routes.as_ref().map(|routes| {
                                build_docs_source_map(DocsSourceMapOptions {
                                    collections: routes.clone(),
                                })
                            });
                        let generation = Arc::new(Generation {
                            revision: format!("{}.{}", index.revision, state.serial),
                            roots,
                            canonical_roots,
                            pipeline,
                            index,
                            prepared: Mutex::new(PreparedCache::new(self.prepared_limit)),
                        });
                        let superseded_at = self.leases.supersede();
                        if let Some((_, previous)) = state.retained.back_mut() {
                            if previous.is_none() {
                                *previous = Some(superseded_at);
                            }
                        }
                        state.retained.push_back((Arc::clone(&generation), None));
                        self.trim(&mut state);
                        state.current = Some(generation);
                    }
                    state.force_new = false;
                    state.fingerprint = Some(fingerprint);
                    state.failure = None;
                    state.reported = None;
                }
                Err(e) => {
                    if state.current.is_none() {
                        return Err(ContentHostError::new(
                            "source-failed",
                            format!("content source \"{}\" failed to open: {e}", self.source),
                        ));
                    }
                    let message = e.to_string();
                    if report && state.reported.as_deref() != Some(message.as_str()) {
                        eprintln!(
                            "zfb: content source \"{}\" failed to refresh, serving the last good revision: {message}",
                            self.source
                        );
                        state.reported = Some(message.clone());
                    }
                    state.failure = Some(message.clone());
                    failure = Some(message);
                }
            }
        }
        let generation = state.current.as_ref().map(Arc::clone).expect("set above");
        Ok((generation, failure))
    }

    /// Retire the oldest generations beyond the table bound, but never one
    /// that a running JS call may still read (#5338): a render that opened
    /// it before it was superseded keeps it until the render returns.
    fn trim(&self, state: &mut State) {
        while state.retained.len() > self.retained_limit {
            let still_read = matches!(
                state.retained.front(),
                Some((_, Some(superseded_at))) if self.leases.may_be_read(*superseded_at)
            );
            if still_read {
                break;
            }
            state.retained.pop_front();
        }
    }

    fn open(&self) -> Result<Value, ContentHostError> {
        let (generation, _) = self.refresh(true)?;
        Ok(json!({
            "revision": generation.revision,
            "collections": generation.index.collections,
        }))
    }

    /// Commit the latest generation without a JS call (dev bundle baseline).
    pub(crate) fn open_generation(&self) -> Result<Arc<Generation>, ContentHostError> {
        self.refresh(false).map(|(generation, _)| generation)
    }

    /// Count the current refresh failure as printed: the dev tick printed it
    /// as ZB024, so a render that hits it does not print it again.
    pub(crate) fn mark_failure_reported(&self) {
        let mut state = self.lock();
        state.reported = state.failure.clone();
    }

    /// Make the next `open` commit a new generation (fresh prepared cache)
    /// even when the collection files did not change: a rebundle may have
    /// been caused by something a prepared document depends on.
    pub(crate) fn invalidate(&self) {
        let mut state = self.lock();
        state.force_new = true;
        state.fingerprint = None;
    }

    /// Record the generation the published dev bundle and route tables
    /// were computed against.
    pub(crate) fn commit_baseline(&self, mut baseline: Baseline) {
        let mut state = self.lock();
        if baseline.paths_read_bodies.is_none() {
            let inherited = state
                .baseline
                .as_ref()
                .and_then(|previous| previous.paths_read_bodies);
            baseline.paths_read_bodies = Some(inherited.unwrap_or(true));
        }
        state.baseline = Some(baseline);
    }

    /// #4902 — decide whether a tick of in-place content edits can skip the
    /// SSR rebundle. `Ok(n)` (n = edited documents) when every edited path is
    /// an entry of this source whose document is static now and was not an
    /// executable module of the published bundle, and the metadata the
    /// published route tables were computed from is unchanged. The new
    /// generation becomes the baseline. `Err(reason)` means rebundle.
    ///
    /// Committing the baseline moves what the published route tables are
    /// compared against, so the dev tick calls this under the asset
    /// pipeline's tick/request exclusion.
    pub(crate) fn admit_body_only_edits(&self, paths: &[PathBuf]) -> Result<usize, String> {
        let (admitted, baseline) = self.evaluate_body_only_edits(paths)?;
        self.commit_baseline(baseline);
        Ok(admitted)
    }

    /// #4991 — the decision of [`Self::admit_body_only_edits`] without its
    /// commit: the content baseline is left as published, so the dev tick can
    /// ask before it takes the exclusion whether it has to prepare a bundle.
    /// Like any `open`, it may advance the source's current generation.
    ///
    /// The real admit runs later and re-reads the files, so the two can
    /// differ when a file changes in between. Probe `Ok` then admit `Err`
    /// rebundles under the exclusion; probe `Err` prepares a bundle, which is
    /// a superset of what the admit would have served.
    pub(crate) fn probe_body_only_edits(&self, paths: &[PathBuf]) -> Result<usize, String> {
        self.evaluate_body_only_edits(paths)
            .map(|(admitted, _)| admitted)
    }

    /// The shared decision: the number of admitted documents and the
    /// baseline the admit would commit.
    fn evaluate_body_only_edits(&self, paths: &[PathBuf]) -> Result<(usize, Baseline), String> {
        let baseline = {
            let mut state = self.lock();
            // The stat fingerprint cannot see a same-size edit inside the
            // filesystem's mtime granularity; re-read so digests decide.
            state.fingerprint = None;
            state
                .baseline
                .clone()
                .ok_or_else(|| "no published content baseline".to_string())?
        };
        // A route table whose `paths()` read bodies can change with a body
        // edit (#4902); unknown counts as read.
        if baseline.paths_read_bodies != Some(false) {
            return Err("a route's paths() reads document bodies".to_string());
        }
        let (current, failure) = self.refresh(false).map_err(|e| e.message)?;
        if let Some(failure) = failure {
            return Err(format!("content refresh failed ({failure})"));
        }
        if current.metadata() != baseline.generation.metadata() {
            return Err("collection metadata changed".to_string());
        }
        let mut admitted = 0;
        for path in paths {
            let key = current
                .entry_at(path)
                .ok_or_else(|| format!("{} is not a collection entry", path.display()))?;
            if baseline.executable_entries.contains(&key) {
                return Err(format!(
                    "{}/{} was an executable module of the bundle",
                    key.0, key.1
                ));
            }
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
            if baseline.module_inputs.contains(&canonical) {
                return Err(format!(
                    "{}/{} is imported by a bundled module",
                    key.0, key.1
                ));
            }
            match self.prepare_in(&current, &key.0, &key.1) {
                Ok(prepared) if prepared["kind"] == "static" => admitted += 1,
                Ok(_) => return Err(format!("{}/{} now needs executable output", key.0, key.1)),
                Err(e) => return Err(e.message),
            }
        }
        Ok((
            admitted,
            Baseline {
                generation: current,
                ..baseline
            },
        ))
    }

    fn note_body_read(&self) {
        let activity = self.paths_activity;
        if activity.running.load(Ordering::SeqCst) > 0 {
            activity.body_reads.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn check_source(&self, source: &str) -> Result<(), ContentHostError> {
        if source == self.source {
            Ok(())
        } else {
            Err(ContentHostError::new(
                "unsupported-source",
                format!(
                    "this zfb host serves content source \"{}\", not \"{source}\"",
                    self.source
                ),
            ))
        }
    }

    fn generation(&self, revision: &str) -> Result<Arc<Generation>, ContentHostError> {
        let state = self.lock();
        state
            .retained
            .iter()
            .rev()
            .map(|(generation, _)| generation)
            .chain(state.baseline.iter().map(|b| &b.generation))
            .find(|g| g.revision == revision)
            .map(Arc::clone)
            .ok_or_else(|| {
                ContentHostError::new(
                    "revision-retired",
                    format!(
                        "content source \"{}\" no longer holds revision {revision}; open a new view",
                        self.source
                    ),
                )
            })
    }

    fn raw(
        generation: &Generation,
        collection: &str,
        id: &str,
    ) -> Result<String, ContentHostError> {
        generation
            .index
            .sources
            .get(collection)
            .and_then(|m| m.get(id))
            .cloned()
            .ok_or_else(|| {
                ContentHostError::new(
                    "entry-not-found",
                    format!("collection \"{collection}\" has no entry \"{id}\""),
                )
            })
    }

    fn prepare(&self, payload: &EntryPayload) -> Result<Value, ContentHostError> {
        let generation = self.generation(&payload.revision)?;
        self.prepare_in(&generation, &payload.collection, &payload.id)
    }

    fn prepare_in(
        &self,
        generation: &Generation,
        collection: &str,
        id: &str,
    ) -> Result<Value, ContentHostError> {
        let key = (collection.to_string(), id.to_string());
        if let Some(hit) = generation
            .prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
        {
            return Ok(hit);
        }
        let entry = generation.index.entry(collection, id).ok_or_else(|| {
            ContentHostError::new(
                "entry-not-found",
                format!("collection \"{collection}\" has no entry \"{id}\""),
            )
        })?;
        let failed = |message: String| {
            ContentHostError::new(
                "prepare-failed",
                format!("cannot prepare {collection}/{id}: {message}"),
            )
        };
        if entry.format == EntryFormat::Tsx {
            if self.executable_modules {
                return Ok(json!({ "kind": "module" }));
            }
            return Err(failed(
                "runtime sources support Markdown and MDX only; .tsx entries need a snapshot collection".into(),
            ));
        }
        let raw = Self::raw(generation, collection, id)?;
        let root = generation
            .roots
            .get(collection)
            .cloned()
            .unwrap_or_default();
        let path: PathBuf = root.join(Path::new(&entry.path));
        let body = zfb_content::render_metadata::markdown_page_body(&path, &raw);
        let mut pipeline = generation
            .pipeline
            .build_pipeline()
            .map_err(|e| failed(e.to_string()))?;
        if generation.pipeline.resolve_source_map.is_some() {
            pipeline.set_resolve_links_source_file(path.clone());
        }
        self.compiles.fetch_add(1, Ordering::Relaxed);
        let outcome =
            zfb_content::compile_mdx_to_jsx_module_cached(&body, &path, None, Some(&mut pipeline))
                .map_err(|e| failed(e.to_string()))
                .and_then(
                    |compiled| match zfb_build::static_document::static_document_from_module(
                        &compiled.jsx_source,
                    ) {
                        Some(prepared) => Ok(json!({
                            "kind": "static",
                            "document": prepared.document,
                            "headings": prepared.headings,
                        })),
                        None => non_static_answer(&compiled.jsx_source, self.executable_modules)
                            .map_err(failed),
                    },
                );
        if crate::commands::dev::dev_timing_enabled() {
            eprintln!(
                "{}",
                format_content_prepare_timing(
                    &self.source,
                    collection,
                    id,
                    self.compile_count(),
                    PreparedRepresentation::of(&outcome),
                )
            );
        }
        let value = outcome?;
        generation
            .prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, value.clone());
        Ok(value)
    }

    fn read_source(&self, payload: &EntryPayload) -> Result<Value, ContentHostError> {
        let generation = self.generation(&payload.revision)?;
        let raw = Self::raw(&generation, &payload.collection, &payload.id)?;
        let entry = generation
            .index
            .entry(&payload.collection, &payload.id)
            .expect("raw source implies an index entry");
        let root = generation
            .roots
            .get(&payload.collection)
            .cloned()
            .unwrap_or_default();
        let body = zfb_content::render_metadata::markdown_page_body(&root.join(&entry.path), &raw);
        Ok(json!({ "raw": raw, "body": body }))
    }
}

/// The representation a compiled document took, as the `content-prepare`
/// timing line reports it (`PreparedEntry.representation` in route code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreparedRepresentation {
    Static,
    Executable,
    Failed,
}

impl PreparedRepresentation {
    fn of(outcome: &Result<Value, ContentHostError>) -> Self {
        match outcome {
            Ok(value) if value.get("kind").and_then(Value::as_str) == Some("static") => {
                Self::Static
            }
            Ok(_) => Self::Executable,
            Err(_) => Self::Failed,
        }
    }

    fn token(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Executable => "executable",
            Self::Failed => "failed",
        }
    }
}

/// One stderr line per compiled document under `ZFB_DEV_TIMING=1`. The
/// prefix and field order are a parse contract (this repo's e2e needles and
/// downstream probes match `content-prepare: source=\S+ entry=(\S+)`), so new
/// fields are appended at the end.
fn format_content_prepare_timing(
    source: &str,
    collection: &str,
    id: &str,
    compiles: u64,
    representation: PreparedRepresentation,
) -> String {
    format!(
        "[zfb-timing] content-prepare: source={source} entry={collection}/{id} \
         compiles={compiles} representation={}",
        representation.token()
    )
}

/// The answer for a compiled document that is not canonical static output.
/// A module that does not parse never reaches the bundle (the bundler
/// renders it as a fallback and records no import), so asking the provider
/// to load its module would wrongly report a pending rebundle.
fn non_static_answer(jsx_source: &str, executable_modules: bool) -> Result<Value, String> {
    if let Some(diagnostic) = zfb_build::bundler::jsx_module_parse_failure(jsx_source) {
        return Err(format!("its compiled module does not parse: {diagnostic}"));
    }
    if executable_modules {
        Ok(json!({ "kind": "module" }))
    } else {
        Err("runtime sources support the static representation only; this document needs executable output (imports, expressions or exports)".into())
    }
}

fn parse<'a, T: Deserialize<'a>>(op: &str, payload: &'a str) -> Result<T, ContentHostError> {
    serde_json::from_str(payload)
        .map_err(|e| ContentHostError::new("source-failed", format!("malformed {op} payload: {e}")))
}

impl ContentHostService for RuntimeContentService {
    fn call(&self, op: &str, payload: &str) -> Result<Value, ContentHostError> {
        match op {
            "open" => {
                let p: OpenPayload = parse(op, payload)?;
                self.check_source(&p.source)?;
                self.open()
            }
            "prepare" => {
                let p: EntryPayload = parse(op, payload)?;
                self.check_source(&p.source)?;
                self.note_body_read();
                self.prepare(&p)
            }
            "source" => {
                let p: EntryPayload = parse(op, payload)?;
                self.check_source(&p.source)?;
                self.note_body_read();
                self.read_source(&p)
            }
            other => Err(ContentHostError::new(
                "unsupported-source",
                format!("unknown content operation \"{other}\""),
            )),
        }
    }
}

/// The process-wide content service: dispatches each call by its payload's
/// `source` name.
#[derive(Default)]
pub struct ContentSources {
    sources: Vec<Arc<RuntimeContentService>>,
}

impl ContentSources {
    /// Add a source; names must be unique.
    #[must_use]
    pub fn with(mut self, source: Arc<RuntimeContentService>) -> Self {
        self.sources.retain(|s| s.source != source.source);
        self.sources.push(source);
        self
    }

    /// True when no source is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }
}

impl ContentHostService for ContentSources {
    fn call(&self, op: &str, payload: &str) -> Result<Value, ContentHostError> {
        let p: OpenPayload = parse(op, payload)?;
        let source = self
            .sources
            .iter()
            .find(|s| s.source == p.source)
            .ok_or_else(|| {
                ContentHostError::new(
                    "unsupported-source",
                    format!("this zfb host serves no content source \"{}\"", p.source),
                )
            })?;
        source.call(op, payload)
    }
}

/// `paths()` evaluations and the body reads made while one runs,
/// process-wide.
static PATHS_ACTIVITY: PathsActivity = PathsActivity::new();

pub(crate) struct PathsActivity {
    /// Routes whose `paths()` is being evaluated right now.
    running: AtomicUsize,
    /// `prepare`/`source` calls made while any `paths()` ran.
    body_reads: AtomicU64,
}

impl PathsActivity {
    const fn new() -> Self {
        Self {
            running: AtomicUsize::new(0),
            body_reads: AtomicU64::new(0),
        }
    }
}

/// Opened before a dev candidate evaluates its routes' `paths()` (#5272):
/// says whether a body was read while any `paths()` ran since. A read from
/// a render that happens to interleave counts too, which costs the fast
/// path for that one generation only.
#[derive(Clone, Copy)]
pub(crate) struct PathsWindow {
    activity: &'static PathsActivity,
    body_reads: u64,
}

impl PathsWindow {
    pub(crate) fn open() -> Self {
        Self::open_on(&PATHS_ACTIVITY)
    }

    fn open_on(activity: &'static PathsActivity) -> Self {
        Self {
            activity,
            body_reads: activity.body_reads.load(Ordering::SeqCst),
        }
    }

    pub(crate) fn saw_body_reads(&self) -> bool {
        self.activity.body_reads.load(Ordering::SeqCst) != self.body_reads
    }
}

/// The entries the dev server's content walkers have read (#5327): the
/// snapshot, the content index and the runtime sources share it.
pub(crate) static DEV_CONTENT_ENTRIES: EntryGate = EntryGate::new();

/// Marks a `paths()` evaluation for its lifetime. Body reads made meanwhile
/// disable the dev body-only fast path for the route tables being computed
/// (see [`PathsWindow`]).
pub(crate) struct PathsExpansion(&'static PathsActivity);

impl PathsExpansion {
    pub(crate) fn enter() -> Self {
        Self::enter_on(&PATHS_ACTIVITY)
    }

    fn enter_on(activity: &'static PathsActivity) -> Self {
        activity.running.fetch_add(1, Ordering::SeqCst);
        Self(activity)
    }
}

impl Drop for PathsExpansion {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

static DEV_SNAPSHOT_SOURCE: RwLock<Option<Arc<RuntimeContentService>>> = RwLock::new(None);

/// Register (or clear) the dev snapshot source the refresh path consults.
pub(crate) fn set_dev_snapshot_source(source: Option<Arc<RuntimeContentService>>) {
    *DEV_SNAPSHOT_SOURCE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = source;
}

/// The dev snapshot source, when `zfb dev` serves snapshot collections
/// through the host.
pub(crate) fn dev_snapshot_source() -> Option<Arc<RuntimeContentService>> {
    DEV_SNAPSHOT_SOURCE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn config(root: &Path) -> Vec<CollectionConfig> {
        vec![CollectionConfig {
            name: "notes".into(),
            root: root.to_path_buf(),
            include: None,
            exclude: None,
            id_strip_suffix: None,
        }]
    }

    /// Each test service has its own lease table: a lease that another
    /// test (or a V8 render) holds on the process-wide table must not keep
    /// this one's generations.
    fn own_leases(mut s: RuntimeContentService) -> RuntimeContentService {
        s.leases = Box::leak(Box::new(content_host::LeaseTable::new()));
        s
    }

    fn service(root: &Path) -> RuntimeContentService {
        own_leases(RuntimeContentService::new(
            "runtime",
            config(root),
            PipelineSpec::default(),
        ))
    }

    fn dev_service(root: &Path) -> RuntimeContentService {
        own_leases(
            RuntimeContentService::new(DEV_SOURCE, config(root), PipelineSpec::default())
                .with_executable_modules(),
        )
    }

    fn commit(s: &RuntimeContentService, executable: BTreeSet<EntryKey>, inputs: &[&Path]) {
        s.commit_baseline(Baseline {
            generation: s.open_generation().unwrap(),
            executable_entries: executable,
            module_inputs: inputs
                .iter()
                .map(|p| fs::canonicalize(p).unwrap())
                .collect(),
            paths_read_bodies: Some(false),
        });
    }

    fn commit_paths(s: &RuntimeContentService, paths_read_bodies: Option<bool>) {
        s.commit_baseline(Baseline {
            generation: s.open_generation().unwrap(),
            executable_entries: BTreeSet::new(),
            module_inputs: BTreeSet::new(),
            paths_read_bodies,
        });
    }

    fn call(
        s: &impl ContentHostService,
        op: &str,
        payload: Value,
    ) -> Result<Value, ContentHostError> {
        s.call(op, &payload.to_string())
    }

    /// Distinct mtimes are not guaranteed between quick rewrites, so tests
    /// change the size as well.
    fn write(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
    }

    #[test]
    fn open_prepare_and_source_follow_the_captured_revision() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("a.md"),
            "---\ntitle: A\n---\n# Hello\n\nbody one\n",
        );
        let s = service(dir.path());

        let opened = call(&s, "open", json!({"source": "runtime"})).unwrap();
        let r1 = opened["revision"].as_str().unwrap().to_string();
        assert_eq!(opened["collections"]["notes"][0]["id"], "a");
        assert_eq!(opened["collections"]["notes"][0]["data"]["title"], "A");

        // Unchanged files reuse the generation.
        let again = call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(again["revision"], r1.as_str());

        let entry = json!({"source": "runtime", "revision": r1, "collection": "notes", "id": "a"});
        let prepared = call(&s, "prepare", entry.clone()).unwrap();
        assert_eq!(prepared["kind"], "static");
        assert!(prepared["document"].to_string().contains("body one"));
        assert_eq!(prepared["headings"][0]["text"], "Hello");
        // A second prepare is a cache hit.
        call(&s, "prepare", entry.clone()).unwrap();
        assert_eq!(s.compile_count(), 1);

        let src = call(&s, "source", entry.clone()).unwrap();
        assert_eq!(
            src["body"].as_str().unwrap().trim_start(),
            "# Hello\n\nbody one\n"
        );

        // An edit commits a new revision; the old one stays addressable.
        write(
            &dir.path().join("a.md"),
            "---\ntitle: A2\n---\nbody two, longer\n",
        );
        let reopened = call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_ne!(reopened["revision"], r1.as_str());
        let old = call(&s, "prepare", entry).unwrap();
        assert!(old["document"].to_string().contains("body one"));
    }

    #[test]
    fn executable_mdx_and_unknown_revisions_fail_with_codes() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("x.mdx"),
            "export const n = 1 + 1;\n\n{n}\n",
        );
        let s = service(dir.path());
        let r = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        let err = call(
            &s,
            "prepare",
            json!({"source": "runtime", "revision": r, "collection": "notes", "id": "x"}),
        )
        .unwrap_err();
        assert_eq!(err.code, "prepare-failed");
        let err = call(
            &s,
            "prepare",
            json!({"source": "runtime", "revision": "s0", "collection": "notes", "id": "x"}),
        )
        .unwrap_err();
        assert_eq!(err.code, "revision-retired");
        let err = call(&s, "open", json!({"source": "other"})).unwrap_err();
        assert_eq!(err.code, "unsupported-source");
    }

    #[test]
    fn a_failed_refresh_keeps_the_last_good_generation() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a.md"), "---\ntitle: A\n---\nok\n");
        let s = service(dir.path());
        let r1 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        write(
            &dir.path().join("a.md"),
            "---\ntitle: [unclosed\n---\nbroken\n",
        );
        let r2 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert_eq!(r1, r2);

        let empty = tempfile::tempdir().unwrap();
        write(&empty.path().join("b.md"), "---\ntitle: [unclosed\n---\n");
        let err = call(&service(empty.path()), "open", json!({"source": "runtime"})).unwrap_err();
        assert_eq!(err.code, "source-failed");
    }

    #[test]
    fn dev_source_answers_module_for_executable_entries() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("x.mdx"),
            "export const n = 1 + 1;\n\n{n}\n",
        );
        write(
            &dir.path().join("t.tsx"),
            "export const frontmatter = {};\nexport default () => null;\n",
        );
        write(&dir.path().join("s.md"), "plain\n");
        let s = dev_service(dir.path());
        let r = call(&s, "open", json!({"source": "dev"})).unwrap()["revision"].clone();
        let prep = |id: &str| {
            call(
                &s,
                "prepare",
                json!({"source": "dev", "revision": r, "collection": "notes", "id": id}),
            )
            .unwrap()
        };
        assert_eq!(prep("x"), json!({"kind": "module"}));
        assert_eq!(prep("t"), json!({"kind": "module"}));
        assert_eq!(prep("s")["kind"], "static");
    }

    #[test]
    fn content_sources_dispatch_by_name() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        write(&a.path().join("one.md"), "one\n");
        write(&b.path().join("two.md"), "two\n");
        let sources = ContentSources::default()
            .with(Arc::new(service(a.path())))
            .with(Arc::new(dev_service(b.path())));
        let runtime = call(&sources, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(runtime["collections"]["notes"][0]["id"], "one");
        let dev = call(&sources, "open", json!({"source": "dev"})).unwrap();
        assert_eq!(dev["collections"]["notes"][0]["id"], "two");
        let err = call(&sources, "open", json!({"source": "nope"})).unwrap_err();
        assert_eq!(err.code, "unsupported-source");
    }

    #[test]
    fn retention_and_prepared_cache_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        for id in ["a", "b", "c"] {
            write(&dir.path().join(format!("{id}.md")), &format!("{id}\n"));
        }
        let s = service(dir.path()).with_limits(2, 2);
        let r1 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        let entry = |r: &Value, id: &str| json!({"source": "runtime", "revision": r, "collection": "notes", "id": id});
        for id in ["a", "b", "c", "a"] {
            call(&s, "prepare", entry(&r1, id)).unwrap();
        }
        // `a` was evicted by `c` (FIFO, limit 2), so it compiled twice.
        assert_eq!(s.compile_count(), 4);

        write(&dir.path().join("a.md"), "a, second\n");
        let r2 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        write(&dir.path().join("a.md"), "a, third edit\n");
        let r3 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert!(r1 != r2 && r2 != r3);
        // Two generations are retained: r1 is gone, r2 and r3 answer.
        let err = call(&s, "prepare", entry(&r1, "b")).unwrap_err();
        assert_eq!(err.code, "revision-retired");
        call(&s, "prepare", entry(&r2, "b")).unwrap();
        // Re-opening after `revision-retired` serves the latest generation.
        let r4 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert_eq!(r4, r3);
        assert!(call(&s, "prepare", entry(&r4, "a")).unwrap()["document"]
            .to_string()
            .contains("third"));
    }

    /// #5338: with one retained generation (the e2e setting), a render that
    /// opened r1 kept reading it while a watcher tick committed r2; zfb
    /// 10.1.0 retired r1 at once and the render answered 500.
    #[test]
    fn a_running_js_call_keeps_the_revision_it_opened() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a.md"), "a\n");
        write(&dir.path().join("b.md"), "b\n");
        let s = service(dir.path()).with_limits(1, 8);
        let entry = |r: &Value, id: &str| json!({"source": "runtime", "revision": r, "collection": "notes", "id": id});

        let lease = s.leases.lease();
        let r1 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        write(&dir.path().join("a.md"), "a, second\n");
        let r2 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert_ne!(r1, r2);
        call(&s, "prepare", entry(&r1, "b")).expect("r1 is still being read");
        drop(lease);

        // Once the call is over, the bound applies again on the next commit.
        write(&dir.path().join("a.md"), "a, third edit\n");
        let r3 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert_ne!(r2, r3);
        let err = call(&s, "prepare", entry(&r1, "b")).unwrap_err();
        assert_eq!(err.code, "revision-retired");
        let err = call(&s, "prepare", entry(&r2, "b")).unwrap_err();
        assert_eq!(err.code, "revision-retired");
        call(&s, "prepare", entry(&r3, "b")).unwrap();
    }

    #[test]
    fn a_call_that_began_after_the_commit_does_not_keep_the_old_revision() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a.md"), "a\n");
        let s = service(dir.path()).with_limits(1, 8);
        let entry = |r: &Value| json!({"source": "runtime", "revision": r, "collection": "notes", "id": "a"});
        let r1 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        write(&dir.path().join("a.md"), "a, second\n");
        call(&s, "open", json!({"source": "runtime"})).unwrap();
        let _later = s.leases.lease();
        write(&dir.path().join("a.md"), "a, third edit\n");
        call(&s, "open", json!({"source": "runtime"})).unwrap();
        let err = call(&s, "prepare", entry(&r1)).unwrap_err();
        assert_eq!(err.code, "revision-retired");
    }

    /// #5327: zfb 10.1.0 failed the source on one half-written entry, so a
    /// dev server started with it served nothing from the collection. An
    /// entry that never parsed is left out; one that parsed before keeps
    /// its last good revision while it is broken.
    #[test]
    fn an_entry_that_never_parsed_is_left_out_and_a_known_one_keeps_its_revision() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a.md"), "---\ntitle: A\n---\na\n");
        write(&dir.path().join("half.md"), "---\ntitle: Half\n\nopen\n");
        let gate: &'static EntryGate = Box::leak(Box::new(EntryGate::new()));
        let s = service(dir.path()).with_entry_gate(gate);
        let ids = |opened: &Value| -> Vec<String> {
            opened["collections"]["notes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_str().unwrap().to_string())
                .collect()
        };
        let opened = call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(ids(&opened), ["a"]);

        write(&dir.path().join("a.md"), "---\ntitle: A, saving\n\nhalf\n");
        let kept = call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(kept["revision"], opened["revision"]);

        write(&dir.path().join("a.md"), "---\ntitle: A2\n---\na\n");
        write(
            &dir.path().join("half.md"),
            "---\ntitle: Half\n---\nclosed\n",
        );
        let fixed = call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(ids(&fixed), ["a", "half"]);
        assert_eq!(fixed["collections"]["notes"][0]["data"]["title"], "A2");
    }

    /// cli-4: a broken source printed its error on every refresh, twice per
    /// dev tick and again on each request. It is printed once until fixed,
    /// not at all when the dev tick reports it, and again after a fix.
    #[test]
    fn a_refresh_failure_is_reported_once_until_fixed() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        write(&a, "---\ntitle: A\n---\na\n");
        let s = service(dir.path());
        call(&s, "open", json!({"source": "runtime"})).unwrap();
        let broken = "---\ntitle: [unclosed\n---\na\n";
        let reported = |s: &RuntimeContentService| s.lock().reported.clone();

        write(&a, broken);
        s.open_generation().unwrap();
        assert!(s.lock().failure.is_some(), "the tick's refresh fails");
        assert_eq!(reported(&s), None, "the tick's refresh does not print");
        s.mark_failure_reported();
        let first = reported(&s).expect("marked by the tick's ZB024");
        call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(reported(&s).as_deref(), Some(first.as_str()));

        write(&a, "---\ntitle: A2\n---\na\n");
        call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(reported(&s), None);
        assert_eq!(s.lock().failure, None);

        write(&a, broken);
        call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_eq!(
            reported(&s).as_deref(),
            Some(first.as_str()),
            "the same error after a fix is printed again"
        );
    }

    #[test]
    fn invalidate_commits_a_fresh_generation_for_unchanged_files() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("a.md"), "a\n");
        let s = service(dir.path());
        let r1 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        s.invalidate();
        let r2 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert_ne!(r1, r2);
        let r3 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert_eq!(r2, r3);
    }

    #[test]
    fn body_only_static_edits_are_admitted_and_metadata_edits_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        let b = dir.path().join("b.md");
        write(&a, "---\ntitle: A\n---\nalpha one\n");
        write(&b, "---\ntitle: B\n---\nbeta\n");
        let s = dev_service(dir.path());
        let none = BTreeSet::new;
        assert!(s.admit_body_only_edits(std::slice::from_ref(&a)).is_err());
        commit(&s, none(), &[]);

        // Body-only edit: admitted; only `a` is compiled.
        write(&a, "---\ntitle: A\n---\nalpha two, longer\n");
        assert_eq!(s.admit_body_only_edits(std::slice::from_ref(&a)), Ok(1));
        assert_eq!(s.compile_count(), 1);
        let opened = call(&s, "open", json!({"source": "dev"})).unwrap();
        let r = opened["revision"].clone();
        let prepared = call(
            &s,
            "prepare",
            json!({"source": "dev", "revision": r, "collection": "notes", "id": "a"}),
        )
        .unwrap();
        assert!(prepared["document"].to_string().contains("alpha two"));
        assert_eq!(s.compile_count(), 1, "the admission compile is reused");

        // A frontmatter change is a metadata change.
        write(&a, "---\ntitle: A changed\n---\nalpha two, longer\n");
        let reason = s
            .admit_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(reason.contains("metadata"), "{reason}");

        // A document that becomes executable needs a rebundle.
        commit(&s, none(), &[]);
        write(
            &a,
            "---\ntitle: A changed\n---\nexport const n = 2;\n\n{n}\n",
        );
        let reason = s
            .admit_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(reason.contains("executable"), "{reason}");

        // An entry that was an executable module of the bundle needs one too.
        write(&a, "---\ntitle: A changed\n---\nstatic again\n");
        let bundled: BTreeSet<EntryKey> = [("notes".to_string(), "a".to_string())].into();
        commit(&s, bundled, &[]);
        write(&a, "---\ntitle: A changed\n---\nstatic again, longer\n");
        let reason = s
            .admit_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(
            reason.contains("executable module of the bundle"),
            "{reason}"
        );

        // Invalid frontmatter keeps the last good generation and rebundles.
        commit(&s, none(), &[]);
        write(&a, "---\ntitle: [unclosed\n---\nbroken\n");
        let reason = s
            .admit_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(reason.contains("refresh failed"), "{reason}");

        // Paths outside the collection's entries are not admitted.
        write(&a, "---\ntitle: A changed\n---\nstatic again, longer\n");
        let stray = dir.path().join("notes.txt");
        write(&stray, "x");
        assert!(s.admit_body_only_edits(&[stray]).is_err());
    }

    /// #4991 — the probe gives the admit's verdict and leaves the published
    /// baseline alone; the admit that follows commits it.
    #[test]
    fn the_probe_decides_like_the_admit_without_committing_the_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        write(&a, "---\ntitle: A\n---\nalpha one\n");
        let s = dev_service(dir.path());
        assert!(s.probe_body_only_edits(std::slice::from_ref(&a)).is_err());
        commit(&s, BTreeSet::new(), &[]);
        let published = || s.lock().baseline.as_ref().unwrap().generation.clone();
        let before = published();

        write(&a, "---\ntitle: A\n---\nalpha two, longer\n");
        assert_eq!(s.probe_body_only_edits(std::slice::from_ref(&a)), Ok(1));
        assert!(
            Arc::ptr_eq(&before, &published()),
            "a probe must not move the baseline"
        );
        assert_eq!(s.admit_body_only_edits(std::slice::from_ref(&a)), Ok(1));
        let admitted = published();
        assert!(!Arc::ptr_eq(&before, &admitted), "the admit commits");

        // Each refusal the admit gives, the probe gives too, uncommitted.
        write(&a, "---\ntitle: A changed\n---\nalpha two, longer\n");
        let reason = s
            .probe_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(reason.contains("metadata"), "{reason}");
        assert_eq!(
            s.admit_body_only_edits(std::slice::from_ref(&a))
                .unwrap_err(),
            reason
        );
        assert!(Arc::ptr_eq(&admitted, &published()));

        // A file that changes between the probe and the admit: the admit
        // re-reads, so its refusal stands (the tick then rebundles).
        write(&a, "---\ntitle: A\n---\nalpha three, longer\n");
        assert_eq!(s.probe_body_only_edits(std::slice::from_ref(&a)), Ok(1));
        write(&a, "---\ntitle: A again\n---\nalpha three, longer\n");
        assert!(s.admit_body_only_edits(std::slice::from_ref(&a)).is_err());
        assert!(Arc::ptr_eq(&admitted, &published()));
    }

    #[test]
    fn a_same_size_edit_within_mtime_granularity_is_re_read() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        write(&a, "---\ntitle: A\n---\nAAAA\n");
        let s = dev_service(dir.path());
        commit(&s, BTreeSet::new(), &[]);
        let r1 = call(&s, "open", json!({"source": "dev"})).unwrap()["revision"].clone();
        let mtime = fs::metadata(&a).unwrap().modified().unwrap();
        write(&a, "---\ntitle: A\n---\nBBBB\n");
        fs::File::options()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_eq!(s.admit_body_only_edits(std::slice::from_ref(&a)), Ok(1));
        let r2 = call(&s, "open", json!({"source": "dev"})).unwrap()["revision"].clone();
        assert_ne!(r1, r2, "the admitted edit must commit a new generation");
        let prepared = call(
            &s,
            "prepare",
            json!({"source": "dev", "revision": r2, "collection": "notes", "id": "a"}),
        )
        .unwrap();
        assert!(
            prepared["document"].to_string().contains("BBBB"),
            "{prepared}"
        );
    }

    #[test]
    fn an_entry_imported_by_a_bundled_module_is_not_admitted() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        let b = dir.path().join("b.md");
        write(&a, "---\ntitle: A\n---\nalpha\n");
        write(&b, "---\ntitle: B\n---\nbeta\n");
        let s = dev_service(dir.path());
        commit(&s, BTreeSet::new(), &[&a]);
        write(&a, "---\ntitle: A\n---\nalpha, edited\n");
        let reason = s
            .admit_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(reason.contains("imported by a bundled module"), "{reason}");
        write(&b, "---\ntitle: B\n---\nbeta, edited\n");
        commit(&s, BTreeSet::new(), &[&a]);
        assert_eq!(s.admit_body_only_edits(&[b]), Ok(1));
    }

    #[test]
    fn a_body_read_during_paths_disables_the_fast_path_for_that_generation() {
        static ACTIVITY: PathsActivity = PathsActivity::new();
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        write(&a, "---\ntitle: A\n---\nalpha\n");
        let mut s = dev_service(dir.path());
        s.paths_activity = &ACTIVITY;
        let entry = |s: &RuntimeContentService| {
            let r = call(s, "open", json!({"source": "dev"})).unwrap()["revision"].clone();
            json!({"source": "dev", "revision": r, "collection": "notes", "id": "a"})
        };

        // A generation whose paths() read no body; a render-time read
        // leaves the fast path available.
        let window = PathsWindow::open_on(&ACTIVITY);
        drop(PathsExpansion::enter_on(&ACTIVITY));
        call(&s, "prepare", entry(&s)).unwrap();
        commit_paths(&s, Some(window.saw_body_reads()));
        write(&a, "---\ntitle: A\n---\nalpha, edited\n");
        assert_eq!(s.admit_body_only_edits(std::slice::from_ref(&a)), Ok(1));

        // A read while paths() runs disables it for that generation.
        let window = PathsWindow::open_on(&ACTIVITY);
        {
            let _paths = PathsExpansion::enter_on(&ACTIVITY);
            call(&s, "source", entry(&s)).unwrap();
        }
        commit_paths(&s, Some(window.saw_body_reads()));
        write(&a, "---\ntitle: A\n---\nalpha, edited again\n");
        let reason = s
            .admit_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(reason.contains("paths()"), "{reason}");

        // A commit that kept those route tables (no paths() of its own)
        // inherits the verdict instead of assuming no body was read.
        commit_paths(&s, None);
        write(&a, "---\ntitle: A\n---\nalpha, edited a third time\n");
        let reason = s
            .admit_body_only_edits(std::slice::from_ref(&a))
            .unwrap_err();
        assert!(reason.contains("paths()"), "{reason}");

        // The next generation whose paths() read no body enables it again.
        let window = PathsWindow::open_on(&ACTIVITY);
        drop(PathsExpansion::enter_on(&ACTIVITY));
        commit_paths(&s, Some(window.saw_body_reads()));
        write(&a, "---\ntitle: A\n---\nalpha, edited a fourth time\n");
        assert_eq!(s.admit_body_only_edits(std::slice::from_ref(&a)), Ok(1));

        // A read made while the window is open but before the commit (a
        // paths() still running when the candidate is adopted) counts.
        let window = PathsWindow::open_on(&ACTIVITY);
        {
            let _paths = PathsExpansion::enter_on(&ACTIVITY);
            call(&s, "prepare", entry(&s)).unwrap();
            commit_paths(&s, Some(window.saw_body_reads()));
        }
        write(&a, "---\ntitle: A\n---\nalpha, edited a fifth time\n");
        assert!(s.admit_body_only_edits(&[a]).is_err());
    }

    #[test]
    fn an_unknown_first_verdict_takes_the_slow_path() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.md");
        write(&a, "---\ntitle: A\n---\nalpha\n");
        let s = dev_service(dir.path());
        commit_paths(&s, None);
        write(&a, "---\ntitle: A\n---\nalpha, edited\n");
        let reason = s.admit_body_only_edits(&[a]).unwrap_err();
        assert!(reason.contains("paths()"), "{reason}");
    }

    #[test]
    fn edits_reached_through_symlinked_or_dotted_roots_are_admitted() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("shared-docs");
        fs::create_dir_all(dir.path().join("site")).unwrap();
        fs::create_dir_all(&real).unwrap();
        let a = real.join("a.md");
        write(&a, "---\ntitle: A\n---\nalpha\n");

        // Out-of-root spelling: `site/../shared-docs`.
        let dotted = dir.path().join("site").join("..").join("shared-docs");
        let s = dev_service(&dotted);
        commit(&s, BTreeSet::new(), &[]);
        write(&a, "---\ntitle: A\n---\nalpha, edited\n");
        assert_eq!(s.admit_body_only_edits(std::slice::from_ref(&a)), Ok(1));

        #[cfg(unix)]
        {
            let link = dir.path().join("linked-docs");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let s = dev_service(&link);
            commit(&s, BTreeSet::new(), &[]);
            write(&a, "---\ntitle: A\n---\nalpha, edited via the link\n");
            assert_eq!(s.admit_body_only_edits(&[a]), Ok(1));
        }
    }

    #[test]
    fn relative_markdown_links_resolve_like_the_bundler() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("a.md"),
            "---\ntitle: A\n---\nSee [b](./b.md).\n",
        );
        write(&dir.path().join("b.md"), "---\ntitle: B\n---\nbeta\n");
        let routes = vec![CollectionRoute {
            name: "docs".into(),
            dir: dir.path().to_path_buf(),
            route_prefix: "/docs/".into(),
        }];
        // The bundler derives its map from the same routes with this helper.
        let map = build_docs_source_map(DocsSourceMapOptions {
            collections: routes.clone(),
        });
        let expected = map.get(&dir.path().join("b.md")).unwrap().clone();
        assert_eq!(expected, "/docs/b/");
        let s = dev_service(dir.path()).with_resolve_links_routes(Some(routes));
        let r = call(&s, "open", json!({"source": "dev"})).unwrap()["revision"].clone();
        let prepared = call(
            &s,
            "prepare",
            json!({"source": "dev", "revision": r, "collection": "notes", "id": "a"}),
        )
        .unwrap();
        let document = prepared["document"].to_string();
        assert!(document.contains(&format!("\"{expected}\"")), "{document}");
        assert!(!document.contains("./b.md"), "{document}");
    }

    #[test]
    fn an_unparsable_compiled_module_fails_instead_of_asking_for_a_module() {
        // The bundler's own fallback test uses this compiled JSX.
        let reason = non_static_answer("<a>{\\bad}</a>", true).unwrap_err();
        assert!(reason.contains("does not parse"), "{reason}");
        assert_eq!(
            non_static_answer("export const n = 1;\nexport default () => n;\n", true),
            Ok(json!({ "kind": "module" }))
        );
        assert!(non_static_answer("export const n = 1;\n", false).is_err());
    }

    #[test]
    fn the_content_prepare_line_appends_the_representation() {
        assert_eq!(
            format_content_prepare_timing(
                "dev",
                "docs",
                "a",
                3,
                PreparedRepresentation::Static
            ),
            "[zfb-timing] content-prepare: source=dev entry=docs/a compiles=3 representation=static"
        );
        let executable = format_content_prepare_timing(
            "dev",
            "docs",
            "c",
            4,
            PreparedRepresentation::Executable,
        );
        assert!(
            executable.starts_with("[zfb-timing] content-prepare: source=dev entry=docs/c "),
            "{executable}"
        );
        assert!(
            executable.ends_with(" representation=executable"),
            "{executable}"
        );
        assert!(format_content_prepare_timing(
            "runtime",
            "notes",
            "x",
            1,
            PreparedRepresentation::Failed
        )
        .ends_with(" representation=failed"));
    }

    #[test]
    fn the_representation_follows_the_prepare_outcome() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("plain.md"),
            "---\ntitle: P\n---\n\nPlain.\n",
        );
        write(
            &dir.path().join("calc.mdx"),
            "export const n = 1 + 1;\n\n{n}\n",
        );
        let rep = |s: &RuntimeContentService, id: &str| {
            let generation = s.open_generation().unwrap();
            PreparedRepresentation::of(&s.prepare_in(&generation, "notes", id))
        };
        let dev = dev_service(dir.path());
        assert_eq!(rep(&dev, "plain"), PreparedRepresentation::Static);
        assert_eq!(rep(&dev, "calc"), PreparedRepresentation::Executable);
        assert_eq!(
            rep(&service(dir.path()), "calc"),
            PreparedRepresentation::Failed
        );
    }
}
