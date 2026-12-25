//! Refuses to empty an output folder that zfb did not write (R1).
//!
//! `zfb build` empties its output folder before every build. The default
//! `dist/` is emptied as before, without a check: a failed 10.1.0 build, or a
//! build with `emitRoutesManifest: false`, leaves nothing that identifies the
//! folder, so a check would stop the first build after an upgrade. Any other
//! folder is emptied only when it is empty, holds nothing but hidden files,
//! carries zfb's record of an earlier build, or the user passed
//! `--empty-outdir`.
//!
//! The record lives in the project's `.zfb-build/outdir-records/`, outside
//! the published output, one file per output folder so parallel builds never
//! write the same file. A `__zfb/routes.json` inside the folder counts as the
//! record of a build by an older zfb.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use zfb_types::helpers::{canonicalize_existing_prefix, normalize_path_lexical};
use zfb_types::scratch_layout::DEFAULT_SCRATCH_DIR_NAME;

use crate::diagnostics::PlainReport;

const DEFAULT_OUTDIR_NAME: &str = "dist";
const RECORDS_DIR_NAME: &str = "outdir-records";
const LEGACY_RECORD_REL_PATH: &str = "__zfb/routes.json";

/// The flag that allows emptying an unrecorded output folder.
pub(crate) const EMPTY_OUTDIR_FLAG: &str = "--empty-outdir";

/// Permission to empty `outdir`, returned by [`claim_outdir`]. Call
/// [`OutdirClaim::record`] before the folder is emptied, so a build that is
/// interrupted or fails afterwards is still recognised next time.
#[derive(Debug)]
pub(crate) struct OutdirClaim {
    record_file: Option<RecordFile>,
}

#[derive(Debug)]
struct RecordFile {
    path: PathBuf,
    contents: String,
}

impl OutdirClaim {
    pub(crate) fn record(&self) -> Result<()> {
        let Some(record) = &self.record_file else {
            return Ok(());
        };
        if let Some(parent) = record.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        fs::write(&record.path, &record.contents).with_context(|| {
            format!(
                "failed to write the output folder record {}",
                record.path.display()
            )
        })
    }
}

/// Decide whether `outdir` may be emptied. Fails with a report naming the
/// folder and [`EMPTY_OUTDIR_FLAG`] when it holds visible files or folders
/// that zfb has no record of writing.
pub(crate) fn claim_outdir(
    project_root: &Path,
    outdir: &Path,
    empty_outdir: bool,
) -> Result<OutdirClaim> {
    if is_default_outdir(project_root, outdir) {
        return Ok(OutdirClaim { record_file: None });
    }
    let canonical =
        canonicalize_existing_prefix(outdir).unwrap_or_else(|| normalize_path_lexical(outdir));
    let record_file = Some(record_file_for(project_root, &canonical));
    let claim = OutdirClaim { record_file };
    if empty_outdir {
        return Ok(claim);
    }
    let Some(authored) = first_visible_entry(outdir)? else {
        return Ok(claim);
    };
    if has_record(&claim) || outdir.join(LEGACY_RECORD_REL_PATH).is_file() {
        return Ok(claim);
    }
    let shown = shown_path(project_root, outdir);
    Err(PlainReport {
        headline: format!("the output folder `{shown}` holds files that zfb did not write"),
        notes: vec![
            format!(
                "zfb empties its output folder before every build, and it has no record of \
                 building into `{shown}` (found `{authored}`)"
            ),
            "zfb 10.1.0 and earlier emptied any output folder without this check".to_string(),
        ],
        help: Some(format!(
            "if everything in `{shown}` may be deleted, run the build once with \
             `{EMPTY_OUTDIR_FLAG}`; otherwise choose another `--outdir` / `outDir`"
        )),
    }
    .into())
}

fn is_default_outdir(project_root: &Path, outdir: &Path) -> bool {
    normalize_path_lexical(outdir)
        == normalize_path_lexical(&project_root.join(DEFAULT_OUTDIR_NAME))
}

/// The name of the first entry that is not a hidden file. Hidden folders
/// (`.git`, `.vscode`) count: emptying them is never harmless.
fn first_visible_entry(outdir: &Path) -> Result<Option<String>> {
    let entries = match fs::read_dir(outdir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        // Not a directory, or unreadable: the wipe reports it.
        Err(_) => return Ok(None),
    };
    for entry in entries {
        let entry =
            entry.with_context(|| format!("failed to read output folder {}", outdir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !name.starts_with('.') || is_dir {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

fn record_file_for(project_root: &Path, canonical_outdir: &Path) -> RecordFile {
    let contents = format!("{}\n", canonical_outdir.to_string_lossy());
    let digest = Sha256::digest(canonical_outdir.as_os_str().as_encoded_bytes());
    let name: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    RecordFile {
        path: project_root
            .join(DEFAULT_SCRATCH_DIR_NAME)
            .join(RECORDS_DIR_NAME)
            .join(name),
        contents,
    }
}

fn has_record(claim: &OutdirClaim) -> bool {
    claim.record_file.as_ref().is_some_and(|record| {
        fs::read_to_string(&record.path).is_ok_and(|found| found == record.contents)
    })
}

fn shown_path(project_root: &Path, outdir: &Path) -> String {
    let normalized = normalize_path_lexical(outdir);
    match normalized.strip_prefix(normalize_path_lexical(project_root)) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
        _ => normalized.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("pages")).unwrap();
        dir
    }

    fn report(err: &anyhow::Error) -> &PlainReport {
        err.chain()
            .find_map(|cause| cause.downcast_ref::<PlainReport>())
            .expect("a PlainReport")
    }

    #[test]
    fn refuses_an_authored_folder_and_names_the_flag() {
        let dir = project();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/keep.ts"), "authored").unwrap();
        let err = claim_outdir(root, &root.join("src"), false).unwrap_err();
        let report = report(&err);
        assert!(report.headline.contains("`src`"), "{report:?}");
        assert!(report.notes[0].contains("keep.ts"), "{report:?}");
        assert!(report.help.as_deref().unwrap().contains("--empty-outdir"));
    }

    #[test]
    fn refuses_a_sibling_folder_without_a_record() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("p");
        fs::create_dir_all(root.join("pages")).unwrap();
        fs::create_dir_all(parent.path().join("sib")).unwrap();
        fs::write(parent.path().join("sib/notes.txt"), "mine").unwrap();
        let err = claim_outdir(&root, &root.join("../sib"), false).unwrap_err();
        assert!(report(&err).headline.contains("sib"));
    }

    #[test]
    fn accepts_missing_empty_and_hidden_file_only_folders() {
        let dir = project();
        let root = dir.path();
        assert!(claim_outdir(root, &root.join("out"), false).is_ok());
        fs::create_dir_all(root.join("out")).unwrap();
        assert!(claim_outdir(root, &root.join("out"), false).is_ok());
        fs::write(root.join("out/.gitkeep"), "").unwrap();
        assert!(claim_outdir(root, &root.join("out"), false).is_ok());
    }

    #[test]
    fn a_hidden_folder_counts_as_authored() {
        let dir = project();
        let root = dir.path();
        fs::create_dir_all(root.join("out/.git")).unwrap();
        assert!(claim_outdir(root, &root.join("out"), false).is_err());
    }

    #[test]
    fn the_default_dist_is_never_checked() {
        let dir = project();
        let root = dir.path();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::write(root.join("dist/unmarked.txt"), "x").unwrap();
        let claim = claim_outdir(root, &root.join("dist"), false).unwrap();
        claim.record().unwrap();
        assert!(!root.join(".zfb-build").exists());
        assert!(claim_outdir(root, &root.join("./dist/"), false).is_ok());
    }

    #[test]
    fn the_flag_allows_emptying_and_leaves_a_record() {
        let dir = project();
        let root = dir.path();
        fs::create_dir_all(root.join("out")).unwrap();
        fs::write(root.join("out/old.html"), "x").unwrap();
        claim_outdir(root, &root.join("out"), true)
            .unwrap()
            .record()
            .unwrap();
        assert!(claim_outdir(root, &root.join("out"), false).is_ok());
    }

    #[test]
    fn a_record_written_before_a_failed_build_is_accepted() {
        let dir = project();
        let root = dir.path();
        // First build into a missing folder: recorded, then fails after
        // writing part of its output.
        claim_outdir(root, &root.join("out"), false)
            .unwrap()
            .record()
            .unwrap();
        fs::create_dir_all(root.join("out/assets")).unwrap();
        fs::write(root.join("out/assets/a.js"), "x").unwrap();
        assert!(claim_outdir(root, &root.join("out"), false).is_ok());
    }

    #[test]
    fn a_record_of_another_folder_does_not_count() {
        let dir = project();
        let root = dir.path();
        claim_outdir(root, &root.join("a"), false)
            .unwrap()
            .record()
            .unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("b/x.txt"), "x").unwrap();
        assert!(claim_outdir(root, &root.join("b"), false).is_err());
    }

    #[test]
    fn an_older_zfb_routes_manifest_counts_as_the_record() {
        let dir = project();
        let root = dir.path();
        fs::create_dir_all(root.join("out/__zfb")).unwrap();
        fs::write(root.join("out/__zfb/routes.json"), "{}").unwrap();
        fs::write(root.join("out/index.html"), "x").unwrap();
        assert!(claim_outdir(root, &root.join("out"), false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_a_recorded_folder_is_the_same_folder() {
        let dir = project();
        let root = dir.path();
        claim_outdir(root, &root.join("out"), true)
            .unwrap()
            .record()
            .unwrap();
        fs::create_dir_all(root.join("out")).unwrap();
        fs::write(root.join("out/x.html"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("out"), root.join("link")).unwrap();
        assert!(claim_outdir(root, &root.join("link"), false).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_to_an_authored_folder_is_refused() {
        let dir = project();
        let root = dir.path();
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::write(root.join("notes/todo.md"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("notes"), root.join("link")).unwrap();
        assert!(claim_outdir(root, &root.join("link"), false).is_err());
    }
}
