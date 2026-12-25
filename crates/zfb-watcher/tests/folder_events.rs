//! #5299: a folder's own "contents changed" event is dropped, so an edit in
//! `pages/posts` reaches dev as that file alone, while adding, removing and
//! moving files and folders is still delivered, on both backends.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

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
        .map(|change| {
            change
                .path
                .strip_prefix(root)
                .unwrap_or(&change.path)
                .to_string_lossy()
                .replace('\\', "/")
        })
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
    let past = std::time::SystemTime::now() - Duration::from_secs(5);
    for path in [posts.join("a.md"), posts.clone(), root.join("pages")] {
        fs::File::open(&path).unwrap().set_modified(past).unwrap();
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
    fs::File::open(&posts)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(5))
        .unwrap();
    fs::remove_file(posts.join("b.md")).unwrap();
    seen.extend(changes_until(&mut rx, &posts.join("b.md")).await);
    fs::write(root.join("sentinel-3.txt"), "3").unwrap();
    seen.extend(changes_until(&mut rx, &root.join("sentinel-3.txt")).await);
    let got = names(&seen, &root);
    assert!(
        !got.iter().any(|name| name == "pages/posts"),
        "the folder must not be reported for its own listing change: {got:?}"
    );

    // Moving the folder is delivered under its new name.
    let moved = root.join("pages/moved");
    fs::rename(&posts, &moved).unwrap();
    let mut seen = Vec::new();
    let found = tokio::time::timeout(DEADLINE, async {
        while let Some(change) = rx.recv().await {
            let hit = change.path.starts_with(&moved);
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
