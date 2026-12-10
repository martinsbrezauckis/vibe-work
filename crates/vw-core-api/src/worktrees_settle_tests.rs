//! A deleted chat's copy: the count is announced again and the empty folder that held the copy is removed, but only
//! when that folder is Vibe's own (its bucket name, a plain folder, no link on the way).
//! Depends on the real functions over scratch folders; no Vibe.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::broadcast;

use super::{Copy, container_removal_due, remove_empty_container, settle_deleted_copy};
use crate::event::CoreEvent;

const BUCKET: &str = "repository-0123456789ab";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vw-settle-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn changes(rx: &mut broadcast::Receiver<CoreEvent>) -> usize {
    let mut count = 0;
    while let Ok(event) = rx.try_recv() {
        if matches!(event, CoreEvent::WorktreesChanged {}) {
            count += 1;
        }
    }
    count
}

/// The copy `<root>/<bucket>/copy` of the repository folder `repository`, the way the core reads it while it exists.
fn copy_at(root: &Path, bucket: &str, repository: Option<&str>) -> Copy {
    Copy::new(
        root.join(bucket).join("copy"),
        repository.map(str::to_owned),
    )
}

#[test]
fn the_empty_folder_of_a_removed_vibe_copy_goes_and_nothing_else_does() {
    let base = scratch("container");
    let root = base.join("worktrees");
    let container = root.join(BUCKET);
    std::fs::create_dir_all(container.join("copy")).unwrap();
    let copy = copy_at(&root, BUCKET, Some("repository"));
    // The copy is still there: nothing is removed.
    remove_empty_container(&root, &copy);
    assert!(container.join("copy").exists());
    // Gone, but another copy keeps the folder.
    let other = container.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::remove_dir_all(container.join("copy")).unwrap();
    remove_empty_container(&root, &copy);
    assert!(other.exists(), "another copy's folder was touched");
    // Gone and empty: the folder goes, the worktree folder stays.
    std::fs::remove_dir_all(&other).unwrap();
    remove_empty_container(&root, &copy);
    assert!(!container.exists());
    assert!(root.exists(), "the worktree folder itself was removed");
    std::fs::remove_dir_all(&base).unwrap();
}

#[test]
fn an_empty_folder_vibe_did_not_name_is_kept() {
    let base = scratch("not-vibe");
    let root = base.join("worktrees");
    std::fs::create_dir_all(&root).unwrap();
    // Each case: the empty folder a person (or another program) made, with the name it has, and what Vibe Work knows.
    for (bucket, repository) in [
        ("projects", Some("repository")),
        ("repository", Some("repository")),
        ("repository-123", Some("repository")),
        ("repository-0123456789AB", Some("repository")),
        ("repository-0123456789abc", Some("repository")),
        ("other-0123456789ab", Some("repository")),
        (BUCKET, None),
    ] {
        let container = root.join(bucket);
        std::fs::create_dir_all(&container).unwrap();
        remove_empty_container(&root, &copy_at(&root, bucket, repository));
        assert!(container.exists(), "{bucket} ({repository:?}) was removed");
    }
    // The shape is `<bucket>/<copy>`: a copy directly in the worktree folder, or a deeper one, acts on nothing.
    let direct = Copy::new(root.join("copy"), Some("repository".to_owned()));
    remove_empty_container(&root, &direct);
    let deeper = Copy::new(
        root.join(BUCKET).join("a").join("copy"),
        Some("repository".to_owned()),
    );
    std::fs::create_dir_all(root.join(BUCKET)).unwrap();
    remove_empty_container(&root, &deeper);
    assert!(root.join(BUCKET).exists() && root.exists());
    // Outside the worktree folder nothing is removed, even when it is named like Vibe's.
    let outside = base.join(BUCKET);
    std::fs::create_dir_all(&outside).unwrap();
    remove_empty_container(
        &root,
        &Copy::new(outside.join("copy"), Some("repository".into())),
    );
    assert!(outside.exists());
    std::fs::remove_dir_all(&base).unwrap();
}

/// A link at `link` to the folder `target` (a junction on Windows when symbolic links are not allowed).
fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    if std::os::windows::fs::symlink_dir(target, link).is_err() {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn a_link_where_the_folder_should_be_is_not_followed_or_removed() {
    let base = scratch("link");
    let root = base.join("worktrees");
    std::fs::create_dir_all(&root).unwrap();
    // The folder named like Vibe's is a link to an empty folder somewhere else.
    let elsewhere = base.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    link_dir(&elsewhere, &root.join(BUCKET));
    remove_empty_container(&root, &copy_at(&root, BUCKET, Some("repository")));
    assert!(elsewhere.exists(), "the folder behind the link was removed");
    assert!(std::fs::symlink_metadata(root.join(BUCKET)).is_ok());
    std::fs::remove_dir_all(&base).unwrap_or(());
}

#[test]
fn only_a_removal_by_vibe_tidies_the_folder_of_an_explicit_removal() {
    assert!(container_removal_due("removed"));
    for other in [
        "kept_unmanaged",
        "not_found",
        "kept_in_use",
        "kept_error",
        "",
    ] {
        assert!(!container_removal_due(other), "{other}");
    }
}

#[tokio::test]
async fn a_removed_copy_announces_twice_and_leaves_no_empty_folder() {
    let base = scratch("settle");
    let root = base.join("worktrees");
    let copy = copy_at(&root, BUCKET, Some("repository"));
    std::fs::create_dir_all(&copy.folder).unwrap();
    let folder = copy.folder.clone();
    let (events, mut rx) = broadcast::channel(8);
    let task = tokio::spawn(settle_deleted_copy(
        events,
        root.clone(),
        Some(copy),
        Duration::from_secs(10),
    ));
    tokio::time::sleep(Duration::from_millis(100)).await;
    std::fs::remove_dir_all(&folder).unwrap();
    task.await.unwrap();
    assert_eq!(
        changes(&mut rx),
        2,
        "once at the delete, once when the copy was gone"
    );
    assert!(!root.join(BUCKET).exists(), "the empty folder stays behind");
    assert!(root.exists());
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn a_copy_vibe_keeps_is_announced_once_and_its_folder_stays() {
    let base = scratch("kept");
    let root = base.join("worktrees");
    let copy = copy_at(&root, BUCKET, Some("repository"));
    std::fs::create_dir_all(&copy.folder).unwrap();
    let folder = copy.folder.clone();
    let (events, mut rx) = broadcast::channel(8);
    settle_deleted_copy(events, root.clone(), Some(copy), Duration::from_millis(300)).await;
    assert_eq!(changes(&mut rx), 1);
    assert!(folder.exists());
    std::fs::remove_dir_all(&base).unwrap();
}
