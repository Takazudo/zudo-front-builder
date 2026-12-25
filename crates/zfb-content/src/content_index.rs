//! Metadata-only content index (#4900).
//!
//! The index is what a build or dev generation publishes for every
//! configured collection: per entry the id, frontmatter, source format,
//! collection-relative path and a digest of the raw bytes, plus the raw
//! source text keyed separately so a page can read it explicitly. Building
//! it parses frontmatter only — no Markdown/MDX body is compiled and no
//! per-document module is produced. Document preparation is a separate,
//! explicit step (see `@takazudo/zfb/content`'s `ContentView.prepare`).
//!
//! The serialized shape is the `SnapshotProviderInput` the generated entry
//! hands to `createSnapshotProvider`:
//!
//! ```json
//! { "revision": "s…", "collections": { "<name>": [ { "id", "data", "format", "path", "digest" } ] },
//!   "sources": { "<name>": { "<id>": "<raw text>" } } }
//! ```
//!
//! Determinism: collections are a `BTreeMap`, entries are sorted by id and
//! the revision is a digest of the serialized metadata and sources, so two
//! indexes of identical inputs are byte-identical.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sha2::{Digest, Sha256};

use crate::collection::{collect_collection_files, derive_slug_for_file, CollectionFilter};
use crate::content_bridge::CollectionConfig;
use crate::entry_gate::EntryGate;
use crate::frontmatter;
use crate::render_metadata::source_digest;

/// Source format of an indexed entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryFormat {
    /// `.md`
    Md,
    /// `.mdx`
    Mdx,
    /// `.tsx`
    Tsx,
}

impl EntryFormat {
    fn from_path(path: &Path) -> Option<Self> {
        match path.extension().and_then(|s| s.to_str()) {
            Some("md") => Some(Self::Md),
            Some("mdx") => Some(Self::Mdx),
            Some("tsx") => Some(Self::Tsx),
            _ => None,
        }
    }
}

/// One entry's immutable metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexEntry {
    /// Collection-relative id (posix path, extension and `idStripSuffix` removed).
    pub id: String,
    /// Frontmatter as JSON; `{}` when the source had none.
    pub data: JsonValue,
    /// Source format.
    pub format: EntryFormat,
    /// Collection-relative path with `/` separators.
    pub path: String,
    /// `sha256:<hex>` over the raw source bytes.
    pub digest: String,
}

/// A metadata-only index of every configured collection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContentIndex {
    /// `s` + 16 hex digits of a digest over `collections` and `sources`.
    pub revision: String,
    /// Collection name → entries sorted by id.
    pub collections: BTreeMap<String, Vec<IndexEntry>>,
    /// Collection name → id → raw source text.
    pub sources: BTreeMap<String, BTreeMap<String, String>>,
}

impl ContentIndex {
    /// Absolute source path for `(collection, id)`, resolved against the
    /// collection roots the index was built from.
    #[must_use]
    pub fn entry(&self, collection: &str, id: &str) -> Option<&IndexEntry> {
        self.collections
            .get(collection)?
            .binary_search_by(|e| e.id.as_str().cmp(id))
            .ok()
            .and_then(|i| self.collections.get(collection).map(|v| &v[i]))
    }

    /// Serialize to the JSON shape `createSnapshotProvider` accepts.
    ///
    /// # Errors
    /// Forwards `serde_json` failures (non-finite numbers cannot occur in
    /// frontmatter JSON, so this is effectively infallible).
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// Errors produced while indexing.
#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    /// Reading a directory or file failed.
    #[error("collection `{collection}`: cannot read {path}: {source}", path = path.display())]
    Io {
        /// Collection name.
        collection: String,
        /// Offending path.
        path: PathBuf,
        /// IO error.
        #[source]
        source: std::io::Error,
    },
    /// Frontmatter could not be parsed.
    #[error("collection `{collection}`: invalid frontmatter in {path}: {message}", path = path.display())]
    Frontmatter {
        /// Collection name.
        collection: String,
        /// Offending path.
        path: PathBuf,
        /// Parser message.
        message: String,
    },
    /// Include/exclude globs failed to compile.
    #[error("collection `{collection}`: invalid filter: {message}")]
    Filter {
        /// Collection name.
        collection: String,
        /// Compiler message.
        message: String,
    },
    /// Two files derived the same id.
    #[error("collection `{collection}` has two entries with the id {id:?}: {path_a} and {path_b}")]
    DuplicateId {
        /// Collection name.
        collection: String,
        /// Shared id.
        id: String,
        /// First path.
        path_a: String,
        /// Second path.
        path_b: String,
    },
    /// Two configured collections share a name.
    #[error("collection name `{0}` is configured more than once")]
    DuplicateCollection(String),
}

/// Index one collection: frontmatter + digest + raw text per entry. No body
/// is compiled.
///
/// # Errors
/// See [`IndexError`]. A missing root is an empty collection.
pub fn index_collection(
    config: &CollectionConfig,
) -> Result<(Vec<IndexEntry>, BTreeMap<String, String>), IndexError> {
    index_collection_with_gate(config, None)
}

/// [`index_collection`], leaving out the entries `gate` says to (`zfb dev`,
/// see [`crate::entry_gate`]).
///
/// # Errors
/// See [`IndexError`].
pub fn index_collection_with_gate(
    config: &CollectionConfig,
    gate: Option<&EntryGate>,
) -> Result<(Vec<IndexEntry>, BTreeMap<String, String>), IndexError> {
    let filter = CollectionFilter::new(
        config.include.as_deref(),
        config.exclude.as_deref(),
        config.id_strip_suffix.as_deref(),
    )
    .map_err(|e| IndexError::Filter {
        collection: config.name.clone(),
        message: e.to_string(),
    })?;
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    collect_collection_files(&config.root, &mut files, &mut skipped).map_err(|source| {
        IndexError::Io {
            collection: config.name.clone(),
            path: config.root.clone(),
            source,
        }
    })?;
    files.sort();
    if let Some(gate) = gate {
        gate.sync_collection(&config.root, &files);
    }
    let mut entries: Vec<IndexEntry> = Vec::new();
    let mut sources = BTreeMap::new();
    for path in files {
        let Some(id) = derive_slug_for_file(&config.root, &path, &filter) else {
            continue;
        };
        let Some(format) = EntryFormat::from_path(&path) else {
            continue;
        };
        let raw = fs::read_to_string(&path).map_err(|source| IndexError::Io {
            collection: config.name.clone(),
            path: path.clone(),
            source,
        })?;
        let fm = match frontmatter::extract(&path, &raw) {
            Ok(fm) => {
                if let Some(gate) = gate {
                    gate.record_read(&path);
                }
                fm
            }
            Err(e) => {
                let message = e.to_string();
                if gate.is_some_and(|gate| gate.leave_out(&path, &message)) {
                    continue;
                }
                return Err(IndexError::Frontmatter {
                    collection: config.name.clone(),
                    path: path.clone(),
                    message,
                });
            }
        };
        let data = if fm.value.is_null() {
            JsonValue::Object(serde_json::Map::new())
        } else {
            fm.value
        };
        let rel = path.strip_prefix(&config.root).unwrap_or(&path);
        let rel = rel.to_string_lossy().replace('\\', "/");
        entries.push(IndexEntry {
            id: id.clone(),
            data,
            format,
            path: rel,
            digest: source_digest(raw.as_bytes()),
        });
        sources.insert(id, raw);
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    for pair in entries.windows(2) {
        if pair[0].id == pair[1].id {
            return Err(IndexError::DuplicateId {
                collection: config.name.clone(),
                id: pair[0].id.clone(),
                path_a: pair[0].path.clone(),
                path_b: pair[1].path.clone(),
            });
        }
    }
    Ok((entries, sources))
}

/// Index every configured collection and compute the revision.
///
/// # Errors
/// The first collection that fails; see [`IndexError`].
pub fn build_content_index(collections: &[CollectionConfig]) -> Result<ContentIndex, IndexError> {
    build_content_index_with_gate(collections, None)
}

/// [`build_content_index`] through [`index_collection_with_gate`].
///
/// # Errors
/// The first collection that fails; see [`IndexError`].
pub fn build_content_index_with_gate(
    collections: &[CollectionConfig],
    gate: Option<&EntryGate>,
) -> Result<ContentIndex, IndexError> {
    let mut index = ContentIndex::default();
    for config in collections {
        if index.collections.contains_key(&config.name) {
            return Err(IndexError::DuplicateCollection(config.name.clone()));
        }
        let (entries, sources) = index_collection_with_gate(config, gate)?;
        index.collections.insert(config.name.clone(), entries);
        index.sources.insert(config.name.clone(), sources);
    }
    index.revision = revision_of(&index);
    Ok(index)
}

/// `s` + 16 hex digits over the metadata and sources (revision excluded).
#[must_use]
pub fn revision_of(index: &ContentIndex) -> String {
    let mut hasher = Sha256::new();
    let body = serde_json::to_vec(&(&index.collections, &index.sources)).unwrap_or_default();
    hasher.update(&body);
    let digest = hasher.finalize();
    format!("s{}", &hex::encode(digest)[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn indexes_metadata_without_compiling_bodies() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.md", "---\ntitle: A\n---\n# Hi\n");
        // A body the MDX compiler would reject: indexing must not care.
        write(
            tmp.path(),
            "nested/b.mdx",
            "---\ntitle: B\n---\n{ unclosed\n",
        );
        write(tmp.path(), "c.md", "no frontmatter\n");
        let index =
            build_content_index(&[CollectionConfig::new("docs", tmp.path())]).expect("index");
        let docs = &index.collections["docs"];
        let ids: Vec<_> = docs.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["a", "c", "nested/b"]);
        assert_eq!(docs[0].data["title"], "A");
        assert_eq!(docs[1].data, serde_json::json!({}));
        assert_eq!(docs[2].format, EntryFormat::Mdx);
        assert_eq!(docs[2].path, "nested/b.mdx");
        assert!(docs[0].digest.starts_with("sha256:"));
        assert_eq!(index.sources["docs"]["a"], "---\ntitle: A\n---\n# Hi\n");
        assert!(index.revision.starts_with('s') && index.revision.len() == 17);
    }

    /// #5327: in `zfb dev`, an entry whose frontmatter never parsed is left
    /// out and the rest is indexed; one that parsed before fails the index,
    /// so the caller keeps its last good revision.
    #[test]
    fn a_gate_leaves_out_only_entries_that_never_parsed() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.md", "---\ntitle: A\n---\nbody\n");
        write(tmp.path(), "half.md", "---\ntitle: Half\n\nno closing\n");
        let cfg = [CollectionConfig::new("docs", tmp.path())];
        let gate: &'static EntryGate = Box::leak(Box::new(EntryGate::new()));
        assert!(build_content_index(&cfg).is_err(), "no gate: as before");
        let index = build_content_index_with_gate(&cfg, Some(gate)).unwrap();
        let ids: Vec<_> = index.collections["docs"]
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, ["a"]);
        assert_eq!(gate.left_out(), [tmp.path().join("half.md")]);

        write(tmp.path(), "a.md", "---\ntitle: A\n\nsaving\n");
        let err = build_content_index_with_gate(&cfg, Some(gate)).unwrap_err();
        assert!(err.to_string().contains("a.md"), "{err}");

        write(tmp.path(), "a.md", "---\ntitle: A\n---\nbody\n");
        write(tmp.path(), "half.md", "---\ntitle: Half\n---\nfixed\n");
        let index = build_content_index_with_gate(&cfg, Some(gate)).unwrap();
        assert_eq!(index.collections["docs"].len(), 2);
        assert!(gate.left_out().is_empty());
    }

    #[test]
    fn revision_is_deterministic_and_tracks_changes() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.md", "---\ntitle: A\n---\nbody\n");
        let cfg = [CollectionConfig::new("docs", tmp.path())];
        let first = build_content_index(&cfg).unwrap();
        assert_eq!(first, build_content_index(&cfg).unwrap());
        write(tmp.path(), "a.md", "---\ntitle: A\n---\nbody changed\n");
        let second = build_content_index(&cfg).unwrap();
        assert_ne!(first.revision, second.revision);
        assert_eq!(
            first.collections["docs"][0].data,
            second.collections["docs"][0].data
        );
    }

    #[test]
    fn rejects_duplicate_ids_and_bad_frontmatter() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "x.md", "a");
        write(tmp.path(), "x.mdx", "b");
        let err = build_content_index(&[CollectionConfig::new("docs", tmp.path())]).unwrap_err();
        assert!(matches!(err, IndexError::DuplicateId { .. }), "{err}");

        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "bad.md", "---\ntitle: [unterminated\n---\n");
        let err = build_content_index(&[CollectionConfig::new("docs", tmp.path())]).unwrap_err();
        assert!(matches!(err, IndexError::Frontmatter { .. }), "{err}");
    }

    #[test]
    fn missing_root_is_empty_and_filters_apply() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "keep.md", "k");
        write(tmp.path(), "drop.md", "d");
        let cfg =
            CollectionConfig::new("docs", tmp.path()).with_exclude(Some(vec!["drop.md".into()]));
        let index =
            build_content_index(&[cfg, CollectionConfig::new("none", tmp.path().join("nope"))])
                .unwrap();
        assert_eq!(index.collections["docs"].len(), 1);
        assert!(index.collections["none"].is_empty());
    }
}
