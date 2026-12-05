//! Revert and diff fingerprints must distinguish working-tree byte changes even under a Git SHA-1 collision.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::objects::{TEST_SHA1_COLLISION, TEST_STREAM_COLLISION_ID};
use crate::{Baseline, ChangesError, SessionDir, Target};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn git(repo: &Path, args: &[&str]) {
    let status = vw_platform::process_command::hidden("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status();
    assert!(
        status.is_ok_and(|s| s.success()),
        "git {args:?} failed in {}",
        repo.display()
    );
}

fn setup_repo(tag: &str, files: &[(&str, &[u8])]) -> (PathBuf, PathBuf, Baseline) {
    let base = std::env::temp_dir().join(format!(
        "vw-strong-hash-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let repo = base.join("repo");
    let data = base.join("data");
    assert!(std::fs::create_dir_all(&repo).is_ok());
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Example"]);
    git(&repo, &["config", "user.email", "example@example.test"]);
    for (name, bytes) in files {
        assert!(std::fs::write(repo.join(name), bytes).is_ok());
        git(&repo, &["add", name]);
    }
    git(&repo, &["commit", "-qm", "Start"]);
    assert!(crate::prepare_root(&data).is_ok());
    let discovered = match crate::discover(&repo) {
        Ok(Some(r)) => r,
        other => panic!("repo discover failed: {other:?}"),
    };
    let session = match SessionDir::open(&data, "s") {
        Ok(s) => s,
        Err(err) => panic!("session open failed: {err}"),
    };
    let baseline = match Baseline::take(discovered, session) {
        Ok(b) => b,
        Err(err) => panic!("baseline take failed: {err}"),
    };
    (base, repo, baseline)
}

fn set_time(path: &Path, time: SystemTime) {
    let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) else {
        panic!("open for set_modified failed: {}", path.display());
    };
    assert!(file.set_modified(time).is_ok());
}

fn reset_collision_hooks() {
    TEST_SHA1_COLLISION.with(|slot| *slot.borrow_mut() = None);
    TEST_STREAM_COLLISION_ID.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn revert_all_refuses_when_working_file_changes_with_colliding_git_blob_id() {
    reset_collision_hooks();
    let (base, repo, baseline) = setup_repo("all", &[("notes.txt", b"baseline line\n")]);
    let target = repo.join("notes.txt");
    let v1 = b"version one!\n";
    let v2 = b"version two!\n";
    assert!(std::fs::write(&target, v1).is_ok());
    let diff = match crate::refresh(&baseline) {
        Ok(diff) => diff,
        Err(err) => panic!("refresh failed: {err}"),
    };
    let Some(entry) = diff.file("notes.txt") else {
        panic!("notes.txt missing from diff");
    };
    let Some(blob_v1) = entry.blob.clone() else {
        panic!("notes.txt blob missing");
    };
    let time = match std::fs::metadata(&target).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(err) => panic!("metadata failed: {err}"),
    };

    TEST_SHA1_COLLISION.with(|slot| *slot.borrow_mut() = Some((v2.to_vec(), blob_v1)));
    assert!(std::fs::write(&target, v2).is_ok());
    set_time(&target, time);

    let result = crate::review::revert(
        &baseline,
        &Target::All {
            fingerprint: diff.fingerprint,
        },
        &[],
    );
    reset_collision_hooks();
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "colliding SHA-1 change must make Target::All stale: {result:?}"
    );
    assert_eq!(std::fs::read(&target).unwrap_or_default(), v2);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn revert_file_and_hunk_after_compute_refuse_colliding_working_bytes() {
    reset_collision_hooks();
    let (base, repo, baseline) = setup_repo("row", &[("notes.txt", b"baseline line\n")]);
    let target = repo.join("notes.txt");
    let v1 = b"version one!\n";
    let v2 = b"version two!\n";
    assert!(std::fs::write(&target, v1).is_ok());
    let diff = match crate::refresh(&baseline) {
        Ok(diff) => diff,
        Err(err) => panic!("refresh failed: {err}"),
    };
    let Some(entry) = diff.file("notes.txt") else {
        panic!("notes.txt missing from diff");
    };
    let blob_v1 = entry.blob.clone();
    let Some(blob_hex) = blob_v1.clone() else {
        panic!("notes.txt blob missing");
    };
    let Some(hunk_id) = entry.hunks.first().map(|h| h.id.clone()) else {
        panic!("expected a hunk for notes.txt");
    };
    let time = match std::fs::metadata(&target).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(err) => panic!("metadata failed: {err}"),
    };

    let insensitive = crate::worktree::case_insensitive(&repo);
    let swap = || {
        TEST_SHA1_COLLISION.with(|slot| *slot.borrow_mut() = Some((v2.to_vec(), blob_hex.clone())));
        assert!(std::fs::write(&target, v2).is_ok());
        set_time(&target, time);
    };
    let file_res = super::revert_hooked(
        &baseline,
        &Target::File {
            path: "notes.txt".into(),
            blob: blob_v1.clone(),
        },
        &[],
        insensitive,
        swap,
    );
    reset_collision_hooks();
    assert!(
        matches!(file_res, Err(ChangesError::Stale { .. })),
        "Target::File must refuse colliding swap before write: {file_res:?}"
    );
    assert_eq!(std::fs::read(&target).unwrap_or_default(), v2);

    assert!(std::fs::write(&target, v1).is_ok());
    let time_hunk = match std::fs::metadata(&target).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(err) => panic!("metadata failed: {err}"),
    };
    let blob_hunk_hex = blob_hex;
    let swap_hunk = move || {
        TEST_SHA1_COLLISION.with(|slot| *slot.borrow_mut() = Some((v2.to_vec(), blob_hunk_hex)));
        assert!(std::fs::write(&target, v2).is_ok());
        set_time(&target, time_hunk);
    };
    let hunk_res = super::revert_hooked(
        &baseline,
        &Target::Hunk {
            path: "notes.txt".into(),
            blob: blob_v1,
            hunk_id,
        },
        &[],
        insensitive,
        swap_hunk,
    );
    reset_collision_hooks();
    assert!(
        matches!(hunk_res, Err(ChangesError::Stale { .. })),
        "Target::Hunk must refuse colliding swap before write: {hunk_res:?}"
    );
    assert_eq!(
        std::fs::read(repo.join("notes.txt")).unwrap_or_default(),
        v2
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn revert_too_large_file_refuses_colliding_streamed_git_id() {
    reset_collision_hooks();
    let len = crate::MAX_COMPARE_BYTES + 1024;
    let initial = vec![b'A'; len];
    let (base, repo, baseline) = setup_repo("large", &[("big.bin", &initial)]);
    let target = repo.join("big.bin");
    let v1 = vec![b'B'; len];
    let mut v2 = vec![b'B'; len];
    v2[len - 1] = b'C';
    assert!(std::fs::write(&target, &v1).is_ok());
    let diff = match crate::refresh(&baseline) {
        Ok(diff) => diff,
        Err(err) => panic!("refresh failed: {err}"),
    };
    let Some(entry) = diff.file("big.bin") else {
        panic!("big.bin missing from diff");
    };
    let Some(blob_hex) = entry.blob.clone() else {
        panic!("big.bin blob missing");
    };
    let time = match std::fs::metadata(&target).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(err) => panic!("metadata failed: {err}"),
    };
    let insensitive = crate::worktree::case_insensitive(&repo);
    let target_swap = target.clone();
    let v2_swap = v2.clone();
    let result = super::revert_hooked(
        &baseline,
        &Target::File {
            path: "big.bin".into(),
            blob: Some(blob_hex.clone()),
        },
        &[],
        insensitive,
        move || {
            TEST_STREAM_COLLISION_ID.with(|slot| *slot.borrow_mut() = Some(blob_hex));
            assert!(std::fs::write(&target_swap, &v2_swap).is_ok());
            set_time(&target_swap, time);
        },
    );
    reset_collision_hooks();
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "TooLarge file must check streamed SHA-256 against colliding Git id: {result:?}"
    );
    assert_eq!(
        std::fs::read(&target).unwrap_or_default().last(),
        Some(&b'C')
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn revert_symlink_refuses_colliding_target_with_sha256() {
    reset_collision_hooks();
    let base = std::env::temp_dir().join(format!(
        "vw-strong-hash-link-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let repo = base.join("repo");
    let data = base.join("data");
    assert!(std::fs::create_dir_all(&repo).is_ok());
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Example"]);
    git(&repo, &["config", "user.email", "example@example.test"]);
    let link = repo.join("link");
    assert!(std::os::unix::fs::symlink("target-base", &link).is_ok());
    git(&repo, &["add", "link"]);
    git(&repo, &["commit", "-qm", "Start"]);
    assert!(crate::prepare_root(&data).is_ok());
    let discovered = match crate::discover(&repo) {
        Ok(Some(r)) => r,
        other => panic!("discover failed: {other:?}"),
    };
    let session = match SessionDir::open(&data, "s") {
        Ok(s) => s,
        Err(err) => panic!("session open failed: {err}"),
    };
    let baseline = match Baseline::take(discovered, session) {
        Ok(b) => b,
        Err(err) => panic!("baseline take failed: {err}"),
    };
    assert!(std::fs::remove_file(&link).is_ok());
    assert!(std::os::unix::fs::symlink("target-v001", &link).is_ok());
    let diff = match crate::refresh(&baseline) {
        Ok(diff) => diff,
        Err(err) => panic!("refresh failed: {err}"),
    };
    let Some(entry) = diff.file("link") else {
        panic!("link missing from diff");
    };
    let Some(blob_hex) = entry.blob.clone() else {
        panic!("link blob missing");
    };
    let result = crate::review::revert_hooked(
        &baseline,
        &Target::File {
            path: "link".into(),
            blob: Some(blob_hex.clone()),
        },
        &[],
        crate::worktree::case_insensitive(&repo),
        || {
            TEST_SHA1_COLLISION
                .with(|slot| *slot.borrow_mut() = Some((b"target-v002".to_vec(), blob_hex)));
            assert!(std::fs::remove_file(&link).is_ok());
            assert!(std::os::unix::fs::symlink("target-v002", &link).is_ok());
        },
    );
    reset_collision_hooks();
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "symlink target swap with colliding SHA-1 must be refused: {result:?}"
    );
    assert_eq!(
        std::fs::read_link(&link).ok().as_deref(),
        Some(Path::new("target-v002"))
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn crlf_file_under_autocrlf_keeps_working_sha256_and_reverts_cleanly() {
    reset_collision_hooks();
    let (base, repo, baseline) = setup_repo("autocrlf", &[("text.txt", b"one\ntwo\n")]);
    git(&repo, &["config", "core.autocrlf", "true"]);
    let target = repo.join("text.txt");
    let updated = SystemTime::now() - Duration::from_secs(10);
    assert!(std::fs::write(&target, b"one\r\ntwo\r\nthree\r\n").is_ok());
    set_time(&target, updated);
    let diff = match crate::refresh(&baseline) {
        Ok(diff) => diff,
        Err(err) => panic!("refresh failed: {err}"),
    };
    let res = crate::review::revert(
        &baseline,
        &Target::All {
            fingerprint: diff.fingerprint,
        },
        &[],
    );
    assert!(res.is_ok(), "autocrlf revert should still succeed: {res:?}");
    assert_eq!(std::fs::read(&target).unwrap_or_default(), b"one\ntwo\n");
    let _ = std::fs::remove_dir_all(&base);
}
