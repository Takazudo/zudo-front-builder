//! Deterministic, gitignore-aware expansion of declared source roots.
use crate::{ExclusionMatcher, PositiveRoot, SourceId, SourcePlan};
use ignore::WalkBuilder;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SKIP: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    "target",
    ".git",
    ".cache",
    ".turbo",
    ".next",
    ".vercel",
    ".zfb-build",
    ".zfb",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpandedFile {
    pub id: SourceId,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WalkDiagnostic {
    pub root_label: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FileSet {
    pub files: Vec<ExpandedFile>,
    pub diagnostics: Vec<WalkDiagnostic>,
}

/// Skipped directory names a declared package root still walks.
pub const PACKAGE_ROOT_TRAVERSES: &[&str] = &["node_modules", "dist"];

/// All source discovery paths apply this file rule before extraction.
pub fn is_candidate_source(path: &Path, accepts_extension: impl FnOnce(&str) -> bool) -> bool {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".d.ts"))
    {
        return false;
    }
    path.extension()
        .and_then(|part| part.to_str())
        .is_some_and(accepts_extension)
}

fn compare_roots(a: &PositiveRoot, b: &PositiveRoot) -> std::cmp::Ordering {
    let a_project = a.label.starts_with("root/");
    let b_project = b.label.starts_with("root/");
    // New project roots own their overlapping files. Keep the historical
    // label/path ordering among all pre-existing root kinds.
    b_project.cmp(&a_project).then_with(|| {
        if a_project && b_project {
            b.resolved_path()
                .components()
                .count()
                .cmp(&a.resolved_path().components().count())
                .then(a.label.cmp(&b.label))
                .then(a.path.cmp(&b.path))
        } else {
            a.label.cmp(&b.label).then(a.path.cmp(&b.path))
        }
    })
}

fn excluded(path: &Path, exclusions: &BTreeSet<PathBuf>) -> bool {
    exclusions.iter().any(|excluded| path.starts_with(excluded))
}

fn compile_author_exclusions(plan: &SourcePlan, out: &mut FileSet) -> Arc<Vec<ExclusionMatcher>> {
    let mut compiled = Vec::new();
    for exclusion in &plan.author_exclusions {
        match exclusion.compile() {
            Ok(matcher) => compiled.push(matcher),
            Err(message) => out.diagnostics.push(WalkDiagnostic {
                root_label: exclusion.origin.clone(),
                message: format!(
                    "invalid source exclusion {:?}: {message}",
                    exclusion.pattern
                ),
            }),
        }
    }
    Arc::new(compiled)
}

fn author_excluded(path: &Path, exclusions: &[ExclusionMatcher]) -> bool {
    if exclusions.is_empty() {
        return false;
    }
    let canonical = fs::canonicalize(path).ok();
    exclusions
        .iter()
        .any(|exclusion| exclusion.matches_identity(path, canonical.as_deref()))
}

fn visit_root(
    root: &PositiveRoot,
    plan: &SourcePlan,
    out: &mut FileSet,
    seen: &mut BTreeSet<PathBuf>,
    exclusions: &BTreeSet<PathBuf>,
    author_exclusions: &Arc<Vec<ExclusionMatcher>>,
    changed: Option<&Path>,
) {
    let declared = root.resolved_path();
    let Ok(resolved) = fs::canonicalize(&declared) else {
        if root.required {
            out.diagnostics.push(WalkDiagnostic {
                root_label: root.label.clone(),
                message: format!(
                    "required source missing or unreadable: {}",
                    declared.display()
                ),
            });
        }
        return;
    };
    if excluded(&resolved, exclusions) || author_excluded(&resolved, author_exclusions) {
        return;
    }
    let is_file = resolved.is_file();
    let changed: Option<Vec<PathBuf>> = if let Some(changed) = changed {
        let Ok(canonical) = fs::canonicalize(changed) else {
            return;
        };
        if is_file {
            if canonical != resolved {
                return;
            }
            Some(vec![canonical])
        } else {
            // #5319: a path below a followed link (the orchestrator maps an
            // edit at a link's target to it) narrows by its spelling, not
            // by its target, which lies outside this root.
            let lexical = match changed.strip_prefix(&declared) {
                Ok(relative) => resolved.join(relative),
                Err(_) => changed.to_path_buf(),
            };
            let narrowed: Vec<PathBuf> = std::iter::once(canonical)
                .chain(std::iter::once(lexical))
                .filter_map(|target| {
                    if target.starts_with(&resolved) {
                        Some(target)
                    } else if resolved.starts_with(&target) {
                        Some(resolved.clone())
                    } else {
                        None
                    }
                })
                .collect();
            if narrowed.is_empty() {
                return;
            }
            Some(narrowed)
        }
    } else {
        None
    };
    // Start at the declared root so ancestor .gitignore rules have exactly
    // the same meaning as a full expansion; prune unrelated branches before
    // descending, rather than walking the entire project.
    let mut builder = WalkBuilder::new(&resolved);
    // #5319: a link whose target stays inside the project is followed like
    // the page and content walks do (R11). A package root keeps links
    // unfollowed: its `node_modules` is mostly links into the store.
    let follow_links = !root.package_root;
    builder
        .require_git(false)
        .follow_links(follow_links)
        .hidden(true);
    if root.package_root {
        // Projects and workspace packages commonly gitignore `node_modules`
        // and `dist`, which are exactly what a package root must reach.
        builder
            .parents(false)
            .ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false);
    }
    let root_path = resolved.clone();
    let filter_exclusions = exclusions.clone();
    let filter_author_exclusions = Arc::clone(author_exclusions);
    let package_root = root.package_root;
    let project_root =
        zfb_types::links::project_root_above(&declared).and_then(|dir| fs::canonicalize(dir).ok());
    let link_roots: Vec<PathBuf> = std::iter::once(resolved.clone())
        .chain(project_root.clone())
        .collect();
    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        let path = entry.path();
        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        let kept = (changed.as_ref().is_none_or(|targets| {
            targets
                .iter()
                .any(|target| path.starts_with(target) || target.starts_with(path))
        })) && !(excluded(path, &filter_exclusions)
            || is_dir && author_excluded(path, &filter_author_exclusions)
            || is_dir
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        SKIP.contains(&name)
                            && !(package_root && PACKAGE_ROOT_TRAVERSES.contains(&name))
                    }));
        // Judge a link only once the walk would enter its path at all, so a
        // linked `node_modules` is pruned by name without a warning.
        kept && (!entry.path_is_symlink()
            || link_target_walkable(
                path,
                &link_roots,
                project_root.as_deref(),
                &filter_exclusions,
            ))
    });
    let mut linked = Vec::new();
    for entry in builder.build() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if follow_links && skipped_link_error(&error) => continue,
            Err(error) => {
                out.diagnostics.push(WalkDiagnostic {
                    root_label: root.label.clone(),
                    message: error.to_string(),
                });
                continue;
            }
        };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.into_path();
        let Ok(canonical) = fs::canonicalize(&path) else {
            continue;
        };
        if canonical != path {
            // Reached through a link: let files reached directly in this
            // root claim their identity first, whatever the walk order.
            linked.push((path, canonical));
            continue;
        }
        add_walked_file(
            root,
            plan,
            out,
            seen,
            exclusions,
            author_exclusions,
            is_file,
            &root_path,
            &path,
            canonical,
        );
    }
    linked.sort();
    for (path, canonical) in linked {
        if excluded(&canonical, exclusions) {
            continue;
        }
        add_walked_file(
            root,
            plan,
            out,
            seen,
            exclusions,
            author_exclusions,
            is_file,
            &root_path,
            &path,
            canonical,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn add_walked_file(
    root: &PositiveRoot,
    plan: &SourcePlan,
    out: &mut FileSet,
    seen: &mut BTreeSet<PathBuf>,
    exclusions: &BTreeSet<PathBuf>,
    author_exclusions: &[ExclusionMatcher],
    is_file: bool,
    root_path: &Path,
    path: &Path,
    canonical: PathBuf,
) {
    {
        if excluded(path, exclusions) || author_excluded(path, author_exclusions) {
            return;
        }
        if !is_candidate_source(path, |ext| plan.extensions.contains(ext)) {
            return;
        }
        let relative = if is_file {
            Path::new(path.file_name().unwrap_or_default())
        } else {
            path.strip_prefix(root_path)
                .expect("walk entry belongs to root")
        };
        let id = match SourceId::new(&root.label, relative) {
            Ok(id) => id,
            Err(message) => {
                out.diagnostics.push(WalkDiagnostic {
                    root_label: root.label.clone(),
                    message,
                });
                return;
            }
        };
        if seen.insert(canonical.clone()) {
            out.files.push(ExpandedFile {
                id,
                path: canonical,
            });
        }
    }
}

/// Whether the walk enters the link at `path`: the R11 rule shared with the
/// page and content walks (target inside the root or the project, not in a
/// folder zfb writes; ZB038 otherwise), plus this walk's own skipped
/// folders and exclusions applied to the target.
fn link_target_walkable(
    path: &Path,
    roots: &[PathBuf],
    project_root: Option<&Path>,
    exclusions: &BTreeSet<PathBuf>,
) -> bool {
    let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
    let verdict = zfb_types::links::link_verdict(path, &roots);
    zfb_types::links::warn_skipped_link(path, &verdict);
    if verdict != zfb_types::links::LinkVerdict::Follow {
        return false;
    }
    let Ok(target) = fs::canonicalize(path) else {
        return false;
    };
    if excluded(&target, exclusions) {
        return false;
    }
    let inside = project_root
        .and_then(|root| target.strip_prefix(root).ok())
        .unwrap_or(&target);
    !inside.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| SKIP.contains(&name))
    })
}

/// A walk error for a link that cannot be followed (a loop, or a target
/// that is gone), warned as ZB038 like the page walk does.
fn skipped_link_error(error: &ignore::Error) -> bool {
    let mut error = error;
    let mut path = None;
    loop {
        match error {
            ignore::Error::WithPath { path: at, err } => {
                path = Some(at.clone());
                error = err;
            }
            ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
                error = err;
            }
            ignore::Error::Loop { child, .. } => {
                zfb_types::links::warn_skipped_link(child, &zfb_types::links::LinkVerdict::Loop);
                return true;
            }
            _ => break,
        }
    }
    let Some(path) = path else {
        return false;
    };
    let is_link = fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
    if is_link && !path.exists() {
        zfb_types::links::warn_skipped_link(&path, &zfb_types::links::LinkVerdict::Broken);
        return true;
    }
    false
}

/// Expand declared roots; explicit roots remain eligible below an ignored parent.
pub fn expand_file_set(plan: &SourcePlan) -> FileSet {
    let exclusions: BTreeSet<_> = plan
        .exclusions
        .iter()
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        .collect();
    let mut out = FileSet::default();
    let author_exclusions = compile_author_exclusions(plan, &mut out);
    let mut seen = BTreeSet::new();
    let mut roots: Vec<_> = plan
        .roots
        .iter()
        .chain(plan.package_sources.values())
        .collect();
    roots.sort_by(|a, b| compare_roots(a, b));
    for root in roots {
        let root_exclusions = exclusions
            .iter()
            .cloned()
            .chain(root.exclusions.iter().map(|path| {
                let declared = root.declaring_dir.join(path);
                fs::canonicalize(&declared).unwrap_or(declared)
            }))
            .collect();
        visit_root(
            root,
            plan,
            &mut out,
            &mut seen,
            &root_exclusions,
            &author_exclusions,
            None,
        );
    }
    out.files.sort_by(|a, b| a.id.cmp(&b.id));
    out.diagnostics.sort_by(|a, b| {
        a.root_label
            .cmp(&b.root_label)
            .then(a.message.cmp(&b.message))
    });
    out
}

/// Expand a changed file or directory using the same root, ignore, and
/// exclusion rules as a complete walk. A created directory may be the only
/// watcher event for all of its children.
pub fn expand_changed_path(plan: &SourcePlan, changed: &Path) -> FileSet {
    let exclusions: BTreeSet<_> = plan
        .exclusions
        .iter()
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        .collect();
    let mut out = FileSet::default();
    let author_exclusions = compile_author_exclusions(plan, &mut out);
    let mut seen = BTreeSet::new();
    let mut roots: Vec<_> = plan
        .roots
        .iter()
        .chain(plan.package_sources.values())
        .collect();
    roots.sort_by(|a, b| compare_roots(a, b));
    for root in roots {
        let declared = root.resolved_path();
        if !declared.exists() && !changed.starts_with(&declared) && !declared.starts_with(changed) {
            continue;
        }
        let root_exclusions = exclusions
            .iter()
            .cloned()
            .chain(root.exclusions.iter().map(|path| {
                let declared = root.declaring_dir.join(path);
                fs::canonicalize(&declared).unwrap_or(declared)
            }))
            .collect();
        visit_root(
            root,
            plan,
            &mut out,
            &mut seen,
            &root_exclusions,
            &author_exclusions,
            Some(changed),
        );
    }
    out.files.sort_by(|a, b| a.id.cmp(&b.id));
    out
}
