//! #5299: a folder's own "contents changed" event is dropped, so an edit in
//! `pages/posts` reaches dev as that file alone, while adding, removing and
//! moving files and folders is still delivered, on both backends.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tempfile::tempdir;
use tokio::sync::mpsc::Receiver;

use zfb_watcher::{Change, WatchBackend, WatchOptions, Watcher};

mod common;

const DEADLINE: Duration = Duration::from_secs(10);

fn start_with(root: &Path, backend: WatchBackend) -> (Watcher, Receiver<Change>) {
    Watcher::start_with_options(
        root,
        std::iter::once("."),
        std::iter::empty::<&Path>(),
        WatchOptions::default().with_backend(backend),
    )
    .expect("start")
}

async fn handshake_live(root: &Path, rx: &mut Receiver<Change>) {
    let res = zfb_test_utils::watcher_live_handshake(
        zfb_test_utils::HandshakeOpts::new(DEADLINE),
        |idx| fs::write(root.join(format!("__wm_{idx}.tmp")), b"warmup\n").expect("marker"),
        || rx.try_recv().is_ok(),
    )
    .await;
    assert!(res.live, "the watcher never delivered a warmup event");
}

fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Set `path`'s mtime; folders included. Windows opens a folder only with
/// `FILE_FLAG_BACKUP_SEMANTICS`, and setting a time needs
/// `FILE_WRITE_ATTRIBUTES`, which a plain read-only open lacks.
fn set_mtime(path: &Path, time: SystemTime) {
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    };
    #[cfg(not(windows))]
    let file = fs::File::open(path);
    file.and_then(|file| file.set_modified(time))
        .unwrap_or_else(|e| panic!("set the mtime of {}: {e}", path.display()));
}

/// `path` as a `/`-separated path under `root`, comparing the canonical
/// forms with any Windows `\\?\` prefix removed (and case-insensitively
/// there). A path outside `root` fails the test, so a check on these names
/// can never pass because the paths were spelled differently.
fn relative(path: &Path, root: &Path) -> String {
    fn plain(path: &Path) -> String {
        let text = real(path).to_string_lossy().replace('\\', "/");
        let text = text.strip_prefix("//?/").unwrap_or(&text).to_string();
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    }
    let (path_text, root_text) = (plain(path), plain(root));
    path_text
        .strip_prefix(&root_text)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("{} is not under {}", path.display(), root.display()))
}

/// Every change delivered until `sentinel` arrives (the sentinel included).
async fn changes_until(rx: &mut Receiver<Change>, sentinel: &Path) -> Vec<Change> {
    let want = real(sentinel);
    let mut seen = Vec::new();
    tokio::time::timeout(DEADLINE, async {
        while let Some(change) = rx.recv().await {
            let done = real(&change.path) == want;
            seen.push(change);
            if done {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never arrived; saw {seen:?}", sentinel.display()));
    seen
}

fn names(changes: &[Change], root: &Path) -> Vec<String> {
    changes
        .iter()
        .map(|change| relative(&change.path, root))
        .collect()
}

async fn folder_events_with(backend: WatchBackend) {
    let tmp = tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize root");
    let posts = root.join("pages/posts");
    fs::create_dir_all(&posts).unwrap();
    fs::write(posts.join("a.md"), "# a\n").unwrap();
    // The poll backend keeps mtimes in whole seconds: backdate the file and
    // its folders so the edit below is newer for both.
    let past = SystemTime::now() - Duration::from_secs(5);
    for path in [posts.join("a.md"), posts.clone(), root.join("pages")] {
        set_mtime(&path, past);
    }
    let (_watcher, mut rx) = start_with(&root, backend);
    handshake_live(&root, &mut rx).await;

    // An edit: the file, never its folder.
    fs::write(posts.join("a.md"), "# a, edited\n").unwrap();
    let mut seen = changes_until(&mut rx, &posts.join("a.md")).await;
    fs::write(root.join("sentinel-1.txt"), "1").unwrap();
    seen.extend(changes_until(&mut rx, &root.join("sentinel-1.txt")).await);
    let got = names(&seen, &root);
    assert!(
        !got.iter()
            .any(|name| name == "pages/posts" || name == "pages"),
        "{got:?}"
    );

    // Adding and removing a file are still delivered, and the folder whose
    // listing (and mtime) changed is not.
    fs::write(posts.join("b.md"), "# b\n").unwrap();
    let mut seen = changes_until(&mut rx, &posts.join("b.md")).await;
    fs::write(root.join("sentinel-2.txt"), "2").unwrap();
    seen.extend(changes_until(&mut rx, &root.join("sentinel-2.txt")).await);
    // Whole-second mtimes: backdate the folder so the removal is newer.
    set_mtime(&posts, SystemTime::now() - Duration::from_secs(5));
    fs::remove_file(posts.join("b.md")).unwrap();
    seen.extend(changes_until(&mut rx, &posts.join("b.md")).await);
    fs::write(root.join("sentinel-3.txt"), "3").unwrap();
    seen.extend(changes_until(&mut rx, &root.join("sentinel-3.txt")).await);
    let got = names(&seen, &root);
    assert!(
        !got.iter().any(|name| name == "pages/posts"),
        "the folder must not be reported for its own listing change: {got:?}"
    );

    // Moving the folder is delivered under its new name (on Windows a
    // rename's To half; on Linux a rename or the folder's create).
    let moved = root.join("pages/moved");
    fs::rename(&posts, &moved).unwrap();
    let mut seen = Vec::new();
    let found = tokio::time::timeout(DEADLINE, async {
        while let Some(change) = rx.recv().await {
            let name = relative(&change.path, &root);
            let hit = name == "pages/moved" || name.starts_with("pages/moved/");
            seen.push(change);
            if hit {
                return;
            }
        }
    })
    .await;
    assert!(
        found.is_ok(),
        "the moved folder must be reported: {:?}",
        names(&seen, &root)
    );
}

#[tokio::test]
async fn folder_content_events_are_dropped_native() {
    folder_events_with(WatchBackend::Native).await;
}

#[tokio::test]
async fn folder_content_events_are_dropped_poll() {
    folder_events_with(common::poll_backend()).await;
}

/// Wait until a change at or under `rel` (a `/`-separated path under
/// `root`) arrives, and return every change seen until then.
async fn changes_until_under(
    rx: &mut Receiver<Change>,
    root: &Path,
    rel: &str,
) -> Result<Vec<Change>, Vec<Change>> {
    let prefix = format!("{rel}/");
    let mut seen = Vec::new();
    let found = tokio::time::timeout(DEADLINE, async {
        while let Some(change) = rx.recv().await {
            let name = relative(&change.path, root);
            let name = name.strip_prefix("./").unwrap_or(&name);
            let hit = name == rel || name.starts_with(&prefix);
            seen.push(change);
            if hit {
                return;
            }
        }
    })
    .await;
    if found.is_ok() {
        Ok(seen)
    } else {
        Err(seen)
    }
}

/// #5383 follow-up: a folder of pages moved out of the watched tree and back
/// keeps its on-disk identity (on Windows, volume serial, file index, and
/// creation time), and on
/// Windows its return is a single Create for the folder, with no event for
/// the files inside. That Create must not be taken for a known folder's
/// listing change, or dev never sees the pages come back.
async fn folder_moved_out_and_back_with(backend: WatchBackend) {
    let tmp = tempdir().expect("tempdir");
    let base = tmp.path().canonicalize().expect("canonicalize tempdir");
    let root = base.join("site");
    let outside = base.join("outside");
    let posts = root.join("pages/posts");
    fs::create_dir_all(&posts).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(posts.join("a.md"), "# a\n").unwrap();
    let (_watcher, mut rx) = start_with(&root, backend);
    handshake_live(&root, &mut rx).await;

    fs::rename(&posts, outside.join("posts")).unwrap();
    let gone = changes_until_under(&mut rx, &root, "pages/posts").await;
    assert!(
        gone.is_ok(),
        "moving the folder out must be reported: {:?}",
        names(&gone.unwrap_or_else(|seen| seen), &root)
    );
    fs::write(root.join("sentinel-out.txt"), "out").unwrap();
    changes_until(&mut rx, &root.join("sentinel-out.txt")).await;

    fs::rename(outside.join("posts"), &posts).unwrap();
    let back = changes_until_under(&mut rx, &root, "pages/posts").await;
    assert!(
        back.is_ok(),
        "the folder moved back into the watched tree must be reported: {:?}",
        names(&back.unwrap_or_else(|seen| seen), &root)
    );
}

#[tokio::test]
async fn a_folder_moved_out_and_back_is_reported_native() {
    folder_moved_out_and_back_with(WatchBackend::Native).await;
}

#[tokio::test]
async fn a_folder_moved_out_and_back_is_reported_poll() {
    folder_moved_out_and_back_with(common::poll_backend()).await;
}
