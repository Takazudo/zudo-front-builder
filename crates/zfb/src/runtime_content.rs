//! Native runtime content source (#4900).
//!
//! Collections configured with `lifetime: "runtime"` are not embedded in the
//! generated entry. Pages read them through `createHostRuntimeProvider`,
//! which calls `globalThis.__zfbHost.content(op, payloadJson)`; this module
//! is the service behind that call.
//!
//! - `open` re-validates the source at read time. A cheap stat fingerprint
//!   (path, mtime, size) reuses the current generation when nothing changed;
//!   otherwise the metadata index is rebuilt and committed atomically as a
//!   new generation. A failed rebuild keeps serving the last good
//!   generation and only fails when there has never been one.
//! - `prepare` addresses an entry by the revision the caller opened, so a
//!   view keeps reading the generation it captured. Retired generations
//!   (beyond a small bounded table) answer `revision-retired`.
//! - Runtime sources support the static representation only: a document
//!   whose compiled module is not canonical static output fails with
//!   `prepare-failed` instead of falling back to executable code, because
//!   there is no bundle to carry a per-document module at request time.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{json, Value};
use zfb_content::content_index::{build_content_index, ContentIndex, EntryFormat};
use zfb_content::{CollectionConfig, PipelineSpec};
use zfb_render::content_host::{ContentHostError, ContentHostService};

/// Generations kept addressable for views that are still rendering.
const RETAINED_GENERATIONS: usize = 8;

type Fingerprint = Vec<(PathBuf, Option<SystemTime>, u64)>;

struct Generation {
    index: ContentIndex,
    roots: BTreeMap<String, PathBuf>,
    prepared: Mutex<HashMap<(String, String), Value>>,
}

#[derive(Default)]
struct State {
    fingerprint: Option<Fingerprint>,
    current: Option<Arc<Generation>>,
    retained: VecDeque<Arc<Generation>>,
}

/// The `zfb dev` runtime content service for one named source.
pub struct RuntimeContentService {
    source: String,
    configs: Vec<CollectionConfig>,
    pipeline: PipelineSpec,
    state: Mutex<State>,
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
    /// Build a service for `configs` (the runtime collections) under the
    /// source name the generated entry passes to `createHostRuntimeProvider`.
    #[must_use]
    pub fn new(source: &str, configs: Vec<CollectionConfig>, pipeline: PipelineSpec) -> Self {
        Self {
            source: source.to_string(),
            configs,
            pipeline,
            state: Mutex::new(State::default()),
        }
    }

    fn check_source(&self, source: &str) -> Result<(), ContentHostError> {
        if source == self.source {
            Ok(())
        } else {
            Err(ContentHostError::new(
                "unsupported-source",
                format!(
                    "this zfb host serves runtime source \"{}\", not \"{source}\"",
                    self.source
                ),
            ))
        }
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

    fn open(&self) -> Result<Value, ContentHostError> {
        let fingerprint = self.fingerprint();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reuse = state.fingerprint.as_ref() == Some(&fingerprint) && state.current.is_some();
        if !reuse {
            match build_content_index(&self.configs) {
                Ok(index) => {
                    let unchanged = state
                        .current
                        .as_ref()
                        .is_some_and(|g| g.index.revision == index.revision);
                    if !unchanged {
                        let generation = Arc::new(Generation {
                            roots: self
                                .configs
                                .iter()
                                .map(|c| (c.name.clone(), c.root.clone()))
                                .collect(),
                            index,
                            prepared: Mutex::new(HashMap::new()),
                        });
                        state.retained.push_back(Arc::clone(&generation));
                        while state.retained.len() > RETAINED_GENERATIONS {
                            state.retained.pop_front();
                        }
                        state.current = Some(generation);
                    }
                    state.fingerprint = Some(fingerprint);
                }
                Err(e) => {
                    if state.current.is_none() {
                        return Err(ContentHostError::new(
                            "source-failed",
                            format!("runtime source \"{}\" failed to open: {e}", self.source),
                        ));
                    }
                    eprintln!(
                        "zfb: runtime source \"{}\" failed to refresh, serving the last good revision: {e}",
                        self.source
                    );
                }
            }
        }
        let generation = state.current.as_ref().map(Arc::clone).expect("set above");
        drop(state);
        Ok(json!({
            "revision": generation.index.revision,
            "collections": generation.index.collections,
        }))
    }

    fn generation(&self, revision: &str) -> Result<Arc<Generation>, ContentHostError> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .retained
            .iter()
            .rev()
            .find(|g| g.index.revision == revision)
            .map(Arc::clone)
            .ok_or_else(|| {
                ContentHostError::new(
                    "revision-retired",
                    format!(
                        "runtime source \"{}\" no longer holds revision {revision}; open a new view",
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
        let key = (payload.collection.clone(), payload.id.clone());
        if let Some(hit) = generation
            .prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
        {
            return Ok(hit.clone());
        }
        let entry = generation
            .index
            .entry(&payload.collection, &payload.id)
            .ok_or_else(|| {
                ContentHostError::new(
                    "entry-not-found",
                    format!(
                        "collection \"{}\" has no entry \"{}\"",
                        payload.collection, payload.id
                    ),
                )
            })?;
        let failed = |message: String| {
            ContentHostError::new(
                "prepare-failed",
                format!(
                    "cannot prepare {}/{}: {message}",
                    payload.collection, payload.id
                ),
            )
        };
        if entry.format == EntryFormat::Tsx {
            return Err(failed(
                "runtime sources support Markdown and MDX only; .tsx entries need a snapshot collection".into(),
            ));
        }
        let raw = Self::raw(&generation, &payload.collection, &payload.id)?;
        let root = generation
            .roots
            .get(&payload.collection)
            .cloned()
            .unwrap_or_default();
        let path: PathBuf = root.join(Path::new(&entry.path));
        let body = zfb_content::render_metadata::markdown_page_body(&path, &raw);
        let mut pipeline = self
            .pipeline
            .build_pipeline()
            .map_err(|e| failed(e.to_string()))?;
        let compiled =
            zfb_content::compile_mdx_to_jsx_module_cached(&body, &path, None, Some(&mut pipeline))
                .map_err(|e| failed(e.to_string()))?;
        let prepared = zfb_build::static_document::static_document_from_module(&compiled.jsx_source)
            .ok_or_else(|| {
                failed(
                    "runtime sources support the static representation only; this document needs executable output (imports, expressions or exports)".into(),
                )
            })?;
        let value = json!({
            "kind": "static",
            "document": prepared.document,
            "headings": prepared.headings,
        });
        generation
            .prepared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, value.clone());
        Ok(value)
    }

    fn source(&self, payload: &EntryPayload) -> Result<Value, ContentHostError> {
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
                self.prepare(&p)
            }
            "source" => {
                let p: EntryPayload = parse(op, payload)?;
                self.check_source(&p.source)?;
                self.source(&p)
            }
            other => Err(ContentHostError::new(
                "unsupported-source",
                format!("unknown content operation \"{other}\""),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn service(root: &Path) -> RuntimeContentService {
        RuntimeContentService::new(
            "runtime",
            vec![CollectionConfig {
                name: "notes".into(),
                root: root.to_path_buf(),
                include: None,
                exclude: None,
                id_strip_suffix: None,
            }],
            PipelineSpec::default(),
        )
    }

    fn call(
        s: &RuntimeContentService,
        op: &str,
        payload: Value,
    ) -> Result<Value, ContentHostError> {
        s.call(op, &payload.to_string())
    }

    #[test]
    fn open_prepare_and_source_follow_the_captured_revision() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("a.md"),
            "---\ntitle: A\n---\n# Hello\n\nbody one\n",
        )
        .unwrap();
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

        let src = call(&s, "source", entry.clone()).unwrap();
        assert_eq!(
            src["body"].as_str().unwrap().trim_start(),
            "# Hello\n\nbody one\n"
        );

        // An edit commits a new revision; the old one stays addressable.
        fs::write(
            dir.path().join("a.md"),
            "---\ntitle: A2\n---\nbody two, longer\n",
        )
        .unwrap();
        let reopened = call(&s, "open", json!({"source": "runtime"})).unwrap();
        assert_ne!(reopened["revision"], r1.as_str());
        let old = call(&s, "prepare", entry).unwrap();
        assert!(old["document"].to_string().contains("body one"));
    }

    #[test]
    fn executable_mdx_and_unknown_revisions_fail_with_codes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("x.mdx"), "export const n = 1 + 1;\n\n{n}\n").unwrap();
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
        fs::write(dir.path().join("a.md"), "---\ntitle: A\n---\nok\n").unwrap();
        let s = service(dir.path());
        let r1 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        fs::write(
            dir.path().join("a.md"),
            "---\ntitle: [unclosed\n---\nbroken\n",
        )
        .unwrap();
        let r2 = call(&s, "open", json!({"source": "runtime"})).unwrap()["revision"].clone();
        assert_eq!(r1, r2);

        let empty = tempfile::tempdir().unwrap();
        fs::write(empty.path().join("b.md"), "---\ntitle: [unclosed\n---\n").unwrap();
        let err = call(&service(empty.path()), "open", json!({"source": "runtime"})).unwrap_err();
        assert_eq!(err.code, "source-failed");
    }
}
