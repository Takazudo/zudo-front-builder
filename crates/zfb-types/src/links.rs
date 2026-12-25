//! Symbolic links in authored folders (R11, #5277).
//!
//! zfb 10.1.0 skipped every symlinked page, content file and public file
//! without a message, while `zfb dev` served a linked public file. A link
//! whose target stays inside the project is now followed like the file or
//! folder it points to; a link that leaves the project, or points nowhere,
//! is skipped with warning ZB038 naming the link.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};

use crate::build_diagnostics::{codes, BuildDiagnostic, DiagnosticSeverity};

/// What to do with a symbolic link.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkVerdict {
    /// The target exists inside one of the allowed roots.
    Follow,
    /// The target exists outside every allowed root.
    Outside(PathBuf),
    /// The target does not exist.
    Broken,
    /// The target is a folder that already contains the link.
    Loop,
    /// The target is, holds or lies inside a folder zfb writes (the output
    /// or work folder): following it would copy zfb's own output again.
    Generated(PathBuf),
}

static GENERATED: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Every followed link and its real target (#5279), so `zfb dev` can watch
/// the target and report an edit there as an edit of the link.
static FOLLOWED: RwLock<BTreeMap<PathBuf, PathBuf>> = RwLock::new(BTreeMap::new());

/// The links followed so far in this process that are still links to the
/// same target. A link deleted, replaced by a plain file or pointed
/// elsewhere is dropped, so an edit at its old target no longer stands for
/// a file that is gone.
pub fn followed_links() -> Vec<(PathBuf, PathBuf)> {
    let mut followed = FOLLOWED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    followed.retain(|link, target| {
        link.symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
            && std::fs::canonicalize(link).is_ok_and(|now| now == *target)
    });
    followed
        .iter()
        .map(|(link, target)| (link.clone(), target.clone()))
        .collect()
}

/// The paths an edit at `path` stands for through followed links: `path`
/// with a link's target prefix replaced by the link. Empty when `path` is
/// not at or below any followed target.
pub fn link_paths_for(path: &Path, links: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    links
        .iter()
        .filter_map(|(link, target)| {
            path.strip_prefix(target).ok().map(|rel| {
                if rel.as_os_str().is_empty() {
                    link.clone()
                } else {
                    link.join(rel)
                }
            })
        })
        .collect()
}

/// Record the folders this command writes (output, scratch, staging), so
/// links into them, or to a folder that holds them, are never followed.
pub fn register_generated_dirs<I: IntoIterator<Item = PathBuf>>(dirs: I) {
    let mut generated = GENERATED
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for dir in dirs {
        let dir = crate::helpers::canonicalize_existing_prefix(&dir).unwrap_or(dir);
        if !generated.contains(&dir) {
            generated.push(dir);
        }
    }
}

/// The registered folder zfb writes that holds `path` (a real path), if any.
pub fn generated_dir_holding(path: &Path) -> Option<PathBuf> {
    GENERATED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|dir| path.starts_with(dir))
        .cloned()
}

/// Classify `link` against `roots` and the registered generated folders,
/// compared by real (canonical) path.
pub fn link_verdict(link: &Path, roots: &[&Path]) -> LinkVerdict {
    let generated = GENERATED
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let verdict = link_verdict_with(link, roots, &generated);
    if verdict == LinkVerdict::Follow {
        if let Ok(target) = std::fs::canonicalize(link) {
            FOLLOWED
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(link.to_path_buf(), target);
        }
    }
    verdict
}

fn link_verdict_with(link: &Path, roots: &[&Path], generated: &[PathBuf]) -> LinkVerdict {
    let Ok(target) = std::fs::canonicalize(link) else {
        return LinkVerdict::Broken;
    };
    if let Some(dir) = generated
        .iter()
        .find(|dir| target.starts_with(dir) || dir.starts_with(&target))
    {
        return LinkVerdict::Generated(dir.clone());
    }
    let inside = roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|root| target.starts_with(root))
            .unwrap_or(false)
    });
    if inside {
        LinkVerdict::Follow
    } else {
        LinkVerdict::Outside(target)
    }
}

const CONFIG_FILES: &[&str] = &[
    "zfb.config.ts",
    "zfb.config.mts",
    "zfb.config.js",
    "zfb.config.mjs",
    "zfb.config.json",
];

/// The nearest folder at or above `start` that holds a zfb config file,
/// the project root as far as a folder walker can tell.
pub fn project_root_above(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| CONFIG_FILES.iter().any(|name| dir.join(name).is_file()))
        .map(Path::to_path_buf)
}

/// Warn once per link and process (ZB038) that `link` is not followed.
pub fn warn_skipped_link(link: &Path, verdict: &LinkVerdict) {
    let reason = match verdict {
        LinkVerdict::Follow => return,
        LinkVerdict::Broken => "its target does not exist".to_string(),
        LinkVerdict::Loop => "it points back to a folder that contains it".to_string(),
        LinkVerdict::Generated(dir) => format!(
            "it points into, or to a folder holding, {}, which zfb writes itself",
            dir.display()
        ),
        LinkVerdict::Outside(target) => format!(
            "it points outside the project, to {}; copy the file into the project instead",
            target.display()
        ),
    };
    static WARNED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let first = WARNED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(link.to_path_buf());
    if !first {
        return;
    }
    let mut diagnostic = BuildDiagnostic::new(
        codes::SKIPPED_SYMLINK,
        DiagnosticSeverity::Warning,
        format!("symbolic link {} is skipped: {reason}", link.display()),
    );
    diagnostic.file = Some(link.to_string_lossy().replace('\\', "/"));
    crate::build_diagnostic_sink::emit(diagnostic);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// #5279: an edit at a followed target stands for the link path.
    #[test]
    fn an_edit_below_a_followed_target_maps_to_the_link() {
        let links = vec![
            (
                PathBuf::from("/p/pages/docs"),
                PathBuf::from("/p/shared/docs"),
            ),
            (
                PathBuf::from("/p/content/a.md"),
                PathBuf::from("/p/drafts/a.md"),
            ),
        ];
        assert_eq!(
            link_paths_for(Path::new("/p/shared/docs/x/y.md"), &links),
            vec![PathBuf::from("/p/pages/docs/x/y.md")]
        );
        assert_eq!(
            link_paths_for(Path::new("/p/drafts/a.md"), &links),
            vec![PathBuf::from("/p/content/a.md")]
        );
        assert!(link_paths_for(Path::new("/p/drafts/b.md"), &links).is_empty());
        assert!(link_paths_for(Path::new("/p/shared/docsx/y.md"), &links).is_empty());
    }

    #[test]
    fn a_followed_link_is_recorded_with_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("shared/a.md"), "a").unwrap();
        let link = root.join("a.md");
        symlink(root.join("shared/a.md"), &link).unwrap();
        assert_eq!(link_verdict(&link, &[root.as_path()]), LinkVerdict::Follow);
        assert!(followed_links().contains(&(link, root.join("shared/a.md"))));
    }

    // A link deleted, replaced by a plain file or pointed elsewhere no
    // longer stands for its old target, so an edit there does not bring
    // back a file that is gone.
    #[test]
    fn a_link_that_is_gone_or_changed_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        let target = root.join("shared/t.md");
        let other = root.join("shared/other.md");
        std::fs::write(&target, "a").unwrap();
        std::fs::write(&other, "o").unwrap();
        let deleted = root.join("deleted.md");
        let replaced = root.join("replaced.md");
        let repointed = root.join("repointed.md");
        for link in [&deleted, &replaced, &repointed] {
            symlink(&target, link).unwrap();
            assert_eq!(link_verdict(link, &[root.as_path()]), LinkVerdict::Follow);
        }
        std::fs::remove_file(&deleted).unwrap();
        std::fs::remove_file(&replaced).unwrap();
        std::fs::write(&replaced, "plain").unwrap();
        std::fs::remove_file(&repointed).unwrap();
        symlink(&other, &repointed).unwrap();
        std::fs::write(&target, "edited").unwrap();

        let followed = followed_links();
        for link in [&deleted, &replaced, &repointed] {
            assert!(
                !followed.iter().any(|(l, _)| l == link),
                "{}",
                link.display()
            );
        }
        assert!(link_paths_for(&target, &followed).is_empty());
    }

    #[test]
    fn links_inside_the_root_are_followed_and_others_are_named() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        let outside = tmp.path().join("outside.txt");
        std::fs::create_dir_all(project.join("shared")).unwrap();
        std::fs::write(project.join("shared/a.txt"), "a").unwrap();
        std::fs::write(&outside, "o").unwrap();
        symlink(project.join("shared/a.txt"), project.join("in.txt")).unwrap();
        symlink(project.join("shared"), project.join("in-dir")).unwrap();
        symlink(&outside, project.join("out.txt")).unwrap();
        symlink(project.join("missing"), project.join("broken.txt")).unwrap();
        let roots = [project.as_path()];
        assert_eq!(
            link_verdict(&project.join("in.txt"), &roots),
            LinkVerdict::Follow
        );
        assert_eq!(
            link_verdict(&project.join("in-dir"), &roots),
            LinkVerdict::Follow
        );
        assert_eq!(
            link_verdict(&project.join("out.txt"), &roots),
            LinkVerdict::Outside(outside.canonicalize().unwrap())
        );
        assert_eq!(
            link_verdict(&project.join("broken.txt"), &roots),
            LinkVerdict::Broken
        );
    }

    #[test]
    fn links_into_or_above_a_generated_folder_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap().join("proj");
        let dist = project.join("dist");
        std::fs::create_dir_all(dist.join("sub")).unwrap();
        std::fs::create_dir_all(project.join("public")).unwrap();
        symlink(&dist, project.join("public/to-dist")).unwrap();
        symlink(dist.join("sub"), project.join("public/to-sub")).unwrap();
        symlink(&project, project.join("public/to-root")).unwrap();
        let roots = [project.as_path()];
        let generated = [dist.clone()];
        for name in ["to-dist", "to-sub", "to-root"] {
            assert_eq!(
                link_verdict_with(&project.join("public").join(name), &roots, &generated),
                LinkVerdict::Generated(dist.clone()),
                "{name}"
            );
        }
    }

    #[test]
    fn the_project_root_is_the_nearest_folder_with_a_config() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(project.join("content/posts")).unwrap();
        std::fs::write(project.join("zfb.config.json"), "{}").unwrap();
        assert_eq!(
            project_root_above(&project.join("content/posts")),
            Some(project.clone())
        );
        assert_eq!(project_root_above(tmp.path()), None);
    }
}
