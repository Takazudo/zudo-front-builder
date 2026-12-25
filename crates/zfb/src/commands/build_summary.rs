//! The lines `zfb build` ends with: where the output went, how much of it
//! there is, how many warnings were printed, and the command to look at it.

use std::path::{Path, PathBuf};

use super::package_manager::{shell_quote, PackageManager};

pub(crate) struct BuildSummary {
    pub pages: usize,
    pub project_root: PathBuf,
    /// The folder the build was published to (after any staging).
    pub outdir: PathBuf,
    /// `--outdir` as typed, when it was given on the command line.
    pub outdir_arg: Option<String>,
}

impl BuildSummary {
    /// The headline (printed after a `✓`) and the `Next:` command.
    pub fn render(&self, seconds: f64, warnings: usize) -> (String, String) {
        let headline = headline(
            self.pages,
            &display_outdir(&self.project_root, &self.outdir),
            seconds,
            dir_size(&self.outdir),
            warnings,
        );
        let next = next_command(
            PackageManager::launcher(),
            has_script(&self.project_root, "preview"),
            self.outdir_arg.as_deref(),
            cfg!(windows),
        );
        (headline, next)
    }
}

fn headline(
    pages: usize,
    outdir: &str,
    seconds: f64,
    size: Option<u64>,
    warnings: usize,
) -> String {
    let pages = plural(pages, "page", "pages");
    let warnings = if warnings == 0 {
        "no warnings".to_string()
    } else {
        plural(warnings, "warning", "warnings")
    };
    let details = match size {
        Some(bytes) => format!("{}, {warnings}", format_size(bytes)),
        None => warnings,
    };
    format!("Built {pages} into {outdir} in {seconds:.2}s ({details})")
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Decimal units, as file managers and hosting dashboards show them.
fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// The output folder relative to the project, with a trailing separator, or
/// its full path when it is outside the project.
fn display_outdir(root: &Path, outdir: &Path) -> String {
    let shown = outdir.strip_prefix(root).unwrap_or(outdir);
    let shown = shown.display().to_string();
    if shown.is_empty() {
        ".".to_string()
    } else {
        format!("{shown}{}", std::path::MAIN_SEPARATOR)
    }
}

/// Total size of the regular files under `dir`, not following links. `None`
/// when any entry cannot be read: the summary then leaves the size out.
fn dir_size(dir: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).ok()? {
            let entry = entry.ok()?;
            let kind = entry.file_type().ok()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                total = total.checked_add(entry.metadata().ok()?.len())?;
            }
        }
    }
    Some(total)
}

fn has_script(root: &Path, name: &str) -> bool {
    std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .is_some_and(|pkg| pkg["scripts"][name].is_string())
}

fn next_command(
    launcher: Option<PackageManager>,
    preview_script: bool,
    outdir_arg: Option<&str>,
    windows: bool,
) -> String {
    let outdir = outdir_arg.map(|dir| format!(" --outdir {}", shell_quote(dir, windows)));
    match launcher {
        Some(pm) if preview_script => {
            let mut command = pm.run_script("preview");
            if let Some(outdir) = outdir {
                // npm passes arguments to the script only after `--`.
                if pm == PackageManager::Npm {
                    command.push_str(" --");
                }
                command.push_str(&outdir);
            }
            command
        }
        _ => format!("zfb preview{}", outdir.unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headline_names_the_folder_pages_size_and_warnings() {
        assert_eq!(
            headline(6, "dist/", 0.594, Some(412_345), 0),
            "Built 6 pages into dist/ in 0.59s (412 KB, no warnings)"
        );
        assert_eq!(
            headline(1, "out/", 2.0, Some(1_400_000), 1),
            "Built 1 page into out/ in 2.00s (1.4 MB, 1 warning)"
        );
        assert_eq!(
            headline(3, "dist/", 1.0, None, 2),
            "Built 3 pages into dist/ in 1.00s (2 warnings)"
        );
    }

    #[test]
    fn sizes_use_decimal_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1_000), "1.0 KB");
        assert_eq!(format_size(9_949), "9.9 KB");
        assert_eq!(format_size(412_345), "412 KB");
        assert_eq!(format_size(999_960), "1.0 MB");
        assert_eq!(format_size(23_456_789), "23 MB");
        assert_eq!(format_size(3_000_000_000), "3.0 GB");
    }

    #[test]
    fn outdir_is_shown_relative_to_the_project() {
        let root = Path::new("/site");
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            display_outdir(root, &root.join("dist")),
            format!("dist{sep}")
        );
        assert_eq!(
            display_outdir(root, Path::new("/elsewhere/out")),
            format!("/elsewhere/out{sep}")
        );
    }

    #[test]
    fn dir_size_adds_up_files_in_subfolders() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("a/b")).unwrap();
        std::fs::write(tmp.path().join("index.html"), [0u8; 100]).unwrap();
        std::fs::write(tmp.path().join("a/b/app.js"), [0u8; 23]).unwrap();
        assert_eq!(dir_size(tmp.path()), Some(123));
        assert_eq!(dir_size(&tmp.path().join("missing")), None);
    }

    #[test]
    fn next_command_follows_the_package_manager_and_outdir() {
        use PackageManager::*;
        assert_eq!(
            next_command(Some(Npm), true, None, false),
            "npm run preview"
        );
        assert_eq!(next_command(Some(Pnpm), true, None, false), "pnpm preview");
        assert_eq!(
            next_command(Some(Bun), true, None, false),
            "bun run preview"
        );
        assert_eq!(next_command(Some(Npm), false, None, false), "zfb preview");
        assert_eq!(next_command(None, true, None, false), "zfb preview");
        assert_eq!(
            next_command(Some(Npm), true, Some("out"), false),
            "npm run preview -- --outdir out"
        );
        assert_eq!(
            next_command(Some(YarnClassic), true, Some("my out"), false),
            "yarn preview --outdir 'my out'"
        );
        assert_eq!(
            next_command(None, false, Some("build/site"), false),
            "zfb preview --outdir build/site"
        );
    }
}
