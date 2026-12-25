//! `zfb dev` (#5327): a collection entry whose frontmatter does not parse
//! failed the whole collection, so a dev server started with one
//! half-written entry served 404 on every route until it was fixed. With an
//! [`EntryGate`], the content walkers leave out an entry that has not once
//! been read correctly in this process, report it once, and keep the rest.
//! An entry that was read correctly before still fails the walk as it
//! always did, so the caller keeps serving its last good content instead of
//! dropping a post from its list while it is being edited.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};
use zfb_types::build_diagnostics::{codes, BuildDiagnostic, DiagnosticSeverity};

/// Entries are keyed by their real path, so the three walkers (and two
/// collection spellings of one folder: a link, `..`) share one record.
#[derive(Default)]
pub struct EntryGate {
    read: Mutex<BTreeSet<PathBuf>>,
    /// Real path -> (the path as walked, for the report; the message).
    reported: Mutex<BTreeMap<PathBuf, (PathBuf, String)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| lexical(path))
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

impl EntryGate {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            read: Mutex::new(BTreeSet::new()),
            reported: Mutex::new(BTreeMap::new()),
        }
    }

    /// The walk of `dir` found `files`: forget the entries under it that
    /// are gone from disk, so a deleted entry written again from scratch
    /// counts as new, and is not listed as left out. `files` is filtered by
    /// the collection's globs, and another collection may share or nest in
    /// `dir`, so an entry missing from `files` alone is kept.
    pub(crate) fn sync_collection(&self, dir: &Path, files: &[PathBuf]) {
        let root = key(dir);
        let present: BTreeSet<PathBuf> = files.iter().map(|file| key(file)).collect();
        let gone = |entry: &PathBuf| {
            entry.starts_with(&root) && !present.contains(entry) && !entry.exists()
        };
        lock(&self.read).retain(|entry| !gone(entry));
        lock(&self.reported).retain(|entry, _| !gone(entry));
    }

    /// `path` was read correctly.
    pub(crate) fn record_read(&self, path: &Path) {
        let key = key(path);
        lock(&self.reported).remove(&key);
        lock(&self.read).insert(key);
    }

    /// The frontmatter of `path` failed with `message`. True when the walk
    /// should leave the entry out: it has never been read correctly. The
    /// first time, and whenever the message changes, it is reported.
    pub(crate) fn leave_out(&self, path: &Path, message: &str) -> bool {
        let key = key(path);
        if lock(&self.read).contains(&key) {
            return false;
        }
        let changed = lock(&self.reported)
            .insert(key, (path.to_path_buf(), message.to_string()))
            .is_none_or(|(_, previous)| previous != message);
        if changed {
            zfb_types::build_diagnostic_sink::emit(left_out_diagnostic(path, message));
        }
        true
    }

    /// Entries the last walks left out, as they were walked.
    #[must_use]
    pub fn left_out(&self) -> Vec<PathBuf> {
        lock(&self.reported)
            .values()
            .map(|(path, _)| path.clone())
            .collect()
    }
}

impl std::fmt::Debug for EntryGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EntryGate").finish_non_exhaustive()
    }
}

/// One gate is one identity: options that carry a gate compare by it.
impl PartialEq for EntryGate {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for EntryGate {}

fn left_out_diagnostic(path: &Path, message: &str) -> BuildDiagnostic {
    let mut diagnostic = BuildDiagnostic::new(
        codes::CONTENT_SNAPSHOT,
        DiagnosticSeverity::Error,
        format!(
            "{message}; this entry is left out until it is fixed, and the rest of its \
             collection is served"
        ),
    );
    let root = zfb_types::links::project_root_above(path);
    diagnostic.file = Some(zfb_diagnostics_relative(path, root.as_deref()));
    diagnostic.line = error_line(message);
    diagnostic
}

/// Project-relative, with `/` on every platform.
fn zfb_diagnostics_relative(path: &Path, root: Option<&Path>) -> String {
    let rel = root
        .and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(path);
    rel.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// The line a frontmatter error points at: the YAML parser's (already in
/// file lines), or the opening `---` of a block that never closes.
fn error_line(message: &str) -> Option<u32> {
    if message.contains("frontmatter unterminated") {
        return Some(1);
    }
    let (_, rest) = message.split_once("line ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_entry_never_read_is_left_out() {
        let gate = EntryGate::new();
        let fresh = Path::new("/p/content/posts/half.md");
        let known = Path::new("/p/content/posts/known.md");
        gate.record_read(known);
        assert!(gate.leave_out(fresh, "frontmatter unterminated: missing closing `---`"));
        assert!(!gate.leave_out(known, "frontmatter unterminated: missing closing `---`"));
        assert_eq!(gate.left_out(), [fresh.to_path_buf()]);
        gate.record_read(fresh);
        assert!(gate.left_out().is_empty());
        assert!(!gate.leave_out(fresh, "frontmatter unterminated: missing closing `---`"));
    }

    #[test]
    fn an_unchanged_error_is_reported_once_and_a_new_one_again() {
        let gate = EntryGate::new();
        let path = Path::new("/p/content/posts/half.md");
        let sink = zfb_types::build_diagnostic_sink::BuildDiagnosticSink::default();
        zfb_types::build_diagnostic_sink::with_sink(&sink, || {
            gate.leave_out(path, "frontmatter unterminated: missing closing `---`");
            gate.leave_out(path, "frontmatter unterminated: missing closing `---`");
            gate.leave_out(path, "invalid YAML in frontmatter: bad at line 2 column 3");
        });
        let mut lines: Vec<_> = sink.snapshot_sorted().into_iter().map(|d| d.line).collect();
        lines.sort();
        assert_eq!(lines, [Some(1), Some(2)]);
    }

    #[cfg(unix)]
    #[test]
    fn two_spellings_of_one_entry_share_its_record() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("content/posts");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("half.md"), "---\n").unwrap();
        std::fs::write(real.join("a.md"), "---\n---\n").unwrap();
        let linked = tmp.path().join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let dotted = tmp.path().join("content/../content/posts");
        let gate = EntryGate::new();
        let sink = zfb_types::build_diagnostic_sink::BuildDiagnosticSink::default();
        zfb_types::build_diagnostic_sink::with_sink(&sink, || {
            assert!(gate.leave_out(&real.join("half.md"), "frontmatter unterminated"));
            assert!(gate.leave_out(&linked.join("half.md"), "frontmatter unterminated"));
            assert!(gate.leave_out(&dotted.join("half.md"), "frontmatter unterminated"));
        });
        assert_eq!(sink.snapshot_sorted().len(), 1);
        gate.record_read(&linked.join("a.md"));
        assert!(!gate.leave_out(&dotted.join("a.md"), "frontmatter unterminated"));
    }

    #[test]
    fn a_deleted_entry_is_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (a, half) = (dir.join("a.md"), dir.join("half.md"));
        std::fs::write(&a, "x").unwrap();
        std::fs::write(&half, "x").unwrap();
        let gate = EntryGate::new();
        gate.record_read(&a);
        assert!(gate.leave_out(&half, "frontmatter unterminated"));
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&half).unwrap();
        gate.sync_collection(dir, &[]);
        assert!(gate.left_out().is_empty());
        // Written again from scratch, half-done: a new entry, left out.
        std::fs::write(&a, "x").unwrap();
        assert!(gate.leave_out(&a, "frontmatter unterminated"));
    }

    #[test]
    fn a_report_names_the_file_and_line() {
        let rendered = left_out_diagnostic(
            Path::new("content/posts/half.md"),
            "frontmatter unterminated: missing closing `---`",
        )
        .render();
        assert!(
            rendered.starts_with("zfb error: ZB024 content/posts/half.md:1: frontmatter"),
            "{rendered}"
        );
        assert_eq!(
            error_line("invalid YAML in frontmatter: did not find expected key at line 3 column 1"),
            Some(3)
        );
    }
}
