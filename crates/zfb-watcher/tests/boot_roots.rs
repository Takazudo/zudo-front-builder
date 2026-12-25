//! R4 (#5279): boot roots that are replaced at their path or appear after
//! start. zfb 10.1.0 registered them once, so `git switch` away from a
//! branch with `pages/` and back left `pages/` unwatched, and a
//! `content/posts` created after `zfb dev` started was never watched.
//!
//! Waits are condition-keyed (a live handshake), never fixed sleeps.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::tempdir;
use tokio::sync::mpsc;
use zfb_test_utils::{watcher_live_handshake, HandshakeOpts};
use zfb_watcher::{Change, Watcher};

const DEBOUNCE: Duration = Duration::from_millis(50);
const DEADLINE: Duration = Duration::from_secs(10);

/// Write fresh files into `dir` until one is delivered.
async fn delivers_from(rx: &mut mpsc::Receiver<Change>, dir: &Path, label: &str) -> bool {
    let marker = format!("sentinel-{label}-");
    watcher_live_handshake(
        HandshakeOpts::new(DEADLINE),
        |idx| {
            std::fs::write(dir.join(format!("{marker}{idx}.txt")), b"x").expect("write sentinel");
        },
        || {
            while let Ok(change) = rx.try_recv() {
                if change.path.parent() == Some(dir)
                    && change
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(&marker))
                {
                    return true;
                }
            }
            false
        },
    )
    .await
    .live
}

/// Wait until a change naming exactly `path` arrives.
async fn wait_for_change_at(rx: &mut mpsc::Receiver<Change>, path: &Path) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(change)) if change.path == path => return,
            Ok(Some(_)) => {}
            Ok(None) => panic!("watcher channel closed"),
            Err(_) => panic!("no change naming {path:?} within {DEADLINE:?}"),
        }
    }
}

fn project() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempdir().expect("tempdir");
    let project = tmp.path().canonicalize().expect("canonicalize").join("app");
    std::fs::create_dir_all(&project).expect("project");
    (tmp, project)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_boot_root_replaced_at_its_path_is_rearmed() {
    let (_tmp, project) = project();
    let pages = project.join("pages");
    std::fs::create_dir_all(&pages).expect("pages");
    let (mut watcher, mut rx) =
        Watcher::start_with_debounce(&project, ["pages"], DEBOUNCE).expect("watcher start");
    assert!(delivers_from(&mut rx, &pages, "before").await);

    // `git switch` to a branch without pages/ and back.
    std::fs::rename(&pages, project.join("pages-away")).expect("move pages away");
    std::fs::create_dir_all(&pages).expect("recreate pages");
    // The root's own re-creation is delivered through its parent.
    wait_for_change_at(&mut rx, &pages).await;

    let armed = watcher.refresh_boot_roots();
    if cfg!(target_os = "macos") {
        // FSEvents watches by path and keeps delivering for the new folder.
        assert!(armed.is_empty(), "{armed:?}");
    } else {
        assert_eq!(armed, vec![pages.clone()]);
    }
    assert!(
        delivers_from(&mut rx, &pages, "after").await,
        "the recreated pages/ must deliver edits"
    );
    assert!(
        watcher.refresh_boot_roots().is_empty(),
        "an unchanged root is not armed again"
    );
    watcher.shutdown().await;
}

/// The 10.1.0 reproduction: the same folder renamed away and back keeps its
/// inode, yet inotify stops delivering for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_boot_root_renamed_away_and_back_is_rearmed() {
    let (_tmp, project) = project();
    let pages = project.join("pages");
    std::fs::create_dir_all(&pages).expect("pages");
    let (mut watcher, mut rx) =
        Watcher::start_with_debounce(&project, ["pages"], DEBOUNCE).expect("watcher start");
    assert!(delivers_from(&mut rx, &pages, "before").await);

    let away = project.join("pages-away");
    std::fs::rename(&pages, &away).expect("move pages away");
    std::fs::rename(&away, &pages).expect("move pages back");
    wait_for_change_at(&mut rx, &pages).await;

    let armed = watcher.refresh_boot_roots();
    if !cfg!(target_os = "macos") {
        assert_eq!(armed, vec![pages.clone()]);
    }
    assert!(
        delivers_from(&mut rx, &pages, "after").await,
        "pages/ moved back must deliver edits"
    );
    watcher.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_boot_root_missing_at_start_is_watched_once_it_appears() {
    let (_tmp, project) = project();
    let content = project.join("content");
    let posts = content.join("posts");
    let (mut watcher, mut rx) =
        Watcher::start_with_debounce(&project, ["content/posts"], DEBOUNCE).expect("watcher start");
    assert!(watcher.refresh_boot_roots().is_empty());

    // The parent appears first; its creation is delivered.
    std::fs::create_dir(&content).expect("content");
    wait_for_change_at(&mut rx, &content).await;
    assert!(watcher.refresh_boot_roots().is_empty());

    // Now the root's own creation is delivered through its new parent.
    std::fs::create_dir(&posts).expect("posts");
    wait_for_change_at(&mut rx, &posts).await;
    assert_eq!(watcher.refresh_boot_roots(), vec![posts.clone()]);
    assert!(
        delivers_from(&mut rx, &posts, "late").await,
        "a root that appeared after start must deliver edits"
    );
    watcher.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_root_watch_does_not_deliver_other_project_files() {
    let (_tmp, project) = project();
    let pages = project.join("pages");
    std::fs::create_dir_all(&pages).expect("pages");
    let (watcher, mut rx) =
        Watcher::start_with_debounce(&project, ["pages"], DEBOUNCE).expect("watcher start");
    std::fs::write(project.join("notes.txt"), b"x").expect("write a root file");
    assert!(delivers_from(&mut rx, &pages, "fence").await);
    // Drain what followed the sentinel in the same batch.
    tokio::time::sleep(DEBOUNCE * 4).await;
    let mut seen = Vec::new();
    while let Ok(change) = rx.try_recv() {
        seen.push(change.path);
    }
    assert!(
        !seen.contains(&project.join("notes.txt")),
        "only the boot root's own name passes the parent watch: {seen:?}"
    );
    watcher.shutdown().await;
}
