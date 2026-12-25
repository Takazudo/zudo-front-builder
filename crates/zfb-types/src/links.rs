//! Symbolic links in authored folders (R11, #5277).
//!
//! zfb 10.1.0 skipped every symlinked page, content file and public file
//! without a message, while `zfb dev` served a linked public file. A link
//! whose target stays inside the project is now followed like the file or
//! folder it points to; a link that leaves the project, or points nowhere,
//! is skipped with warning ZB038 naming the link.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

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
}

/// Classify `link` against `roots`, compared by real (canonical) path.
pub fn link_verdict(link: &Path, roots: &[&Path]) -> LinkVerdict {
    let Ok(target) = std::fs::canonicalize(link) else {
        return LinkVerdict::Broken;
    };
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
