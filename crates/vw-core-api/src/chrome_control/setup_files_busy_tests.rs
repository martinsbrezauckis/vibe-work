//! Windows: checked setup file operations wait out a scanner that holds a file for a moment.
//! A freshly written helper or manifest can be held by a scanner without delete sharing; Connect, Reconnect and
//! Edge registration must wait for it (bounded) instead of failing with "Access is denied" or a sharing violation.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test fixtures panic on failure"
)]
use super::*;
use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecursiveMode, Watcher};
use std::os::windows::fs::OpenOptionsExt as _;
use std::time::{Duration, Instant};

fn folder(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("vw-files-busy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    vw_platform::canonical_plain(&dir).unwrap()
}

#[test]
fn a_new_manifest_is_published_by_rename() {
    let temp = tempfile::tempdir().unwrap();
    let dir = vw_platform::canonical_plain(temp.path()).unwrap();
    let manifest = dir.join("host.json");
    let (events, received) = std::sync::mpsc::channel();
    let mut watcher = notify::recommended_watcher(events).unwrap();
    watcher.watch(&dir, RecursiveMode::NonRecursive).unwrap();

    write(&ChromeControlConfig::default(), &manifest, None, b"{}").unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let publication = loop {
        let event = received
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap()
            .unwrap();
        if event.paths.contains(&manifest)
            && matches!(
                event.kind,
                EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To))
            )
        {
            break event.kind;
        }
    };
    assert_eq!(
        publication,
        EventKind::Modify(ModifyKind::Name(RenameMode::To))
    );
    assert_eq!(std::fs::read(&manifest).unwrap(), b"{}");
}

/// Holds `path` open with every kind of sharing denied, as a scanner does, until `ms` have passed.
/// Returns once the file is held, so the caller's operation always meets the hold.
fn held_for(path: &Path, ms: u64) -> std::thread::JoinHandle<()> {
    held_with(path, 0, ms)
}

/// [`held_for`] with a chosen share mode (1 read, 2 write, 4 delete).
fn held_with(path: &Path, share: u32, ms: u64) -> std::thread::JoinHandle<()> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(share)
        .open(path)
        .unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        drop(file);
    })
}

#[test]
fn reading_a_file_a_scanner_holds_waits_for_it() {
    let dir = folder("read");
    let path = dir.join("host.json");
    std::fs::write(&path, b"{}").unwrap();
    let hold = held_for(&path, 400);
    let bytes = read(&ChromeControlConfig::default(), &path).unwrap();
    assert_eq!(bytes.as_deref(), Some(b"{}".as_slice()));
    hold.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn comparing_a_helper_copy_a_scanner_holds_waits_for_it() {
    let dir = folder("matches");
    let path = dir.join("chrome-control.exe");
    std::fs::write(&path, b"helper").unwrap();
    let hold = held_for(&path, 400);
    assert!(matches(&ChromeControlConfig::default(), &path, b"helper").unwrap());
    hold.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removing_a_file_a_scanner_holds_waits_for_it() {
    let dir = folder("remove");
    let path = dir.join("host.json");
    std::fs::write(&path, b"{}").unwrap();
    let hold = held_for(&path, 400);
    remove(&ChromeControlConfig::default(), &path, b"{}").unwrap();
    hold.join().unwrap();
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_hold_that_never_ends_is_refused_after_the_bounded_wait() {
    let dir = folder("never");
    let path = dir.join("host.json");
    std::fs::write(&path, b"{}").unwrap();
    // Longer than the whole retry schedule (about 3.2 s), so the last attempt still meets the hold.
    let hold = held_for(&path, 6000);
    let started = std::time::Instant::now();
    let error = read(&ChromeControlConfig::default(), &path).unwrap_err();
    assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5), "bounded wait");
    hold.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Runs `change` on another thread once the operation under test has started waiting.
fn after_ms(ms: u64, change: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        change();
    })
}

#[test]
fn a_file_changed_while_the_removal_waits_is_not_removed() {
    let dir = folder("swap-remove");
    let path = dir.join("host.json");
    std::fs::write(&path, br#"{"a":1}"#).unwrap();
    // The hold shares read and write but not delete: the check reads fine, the removal is refused as busy, and the
    // file can still be rewritten by someone else while the removal waits.
    let hold = held_with(&path, 3, 700);
    let rewrite = {
        let path = path.clone();
        after_ms(150, move || std::fs::write(&path, br#"{"b":2}"#).unwrap())
    };
    let error = remove(&ChromeControlConfig::default(), &path, br#"{"a":1}"#).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    rewrite.join().unwrap();
    hold.join().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), br#"{"b":2}"#);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_swapped_in_while_the_open_waits_is_not_accepted() {
    let dir = folder("swap-open");
    let path = dir.join("host.json");
    std::fs::write(&path, br#"{"a":1}"#).unwrap();
    // The hold shares only delete: reading is refused as busy, yet the entry can be moved away and another plain
    // file put at the same name while the open waits.
    let hold = held_with(&path, 4, 700);
    let swap = {
        let (path, moved) = (path.clone(), dir.join("moved.json"));
        after_ms(150, move || {
            std::fs::rename(&path, &moved).unwrap();
            std::fs::write(&path, br#"{"b":2}"#).unwrap();
        })
    };
    let error = read(&ChromeControlConfig::default(), &path).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    swap.join().unwrap();
    hold.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_file_created_after_an_absent_check_is_never_removed() {
    let dir = folder("absent-then-created");
    let path = dir.join("host.json");
    // The name is absent when the removal checks it; another installation creates its manifest there before the
    // unlink would run. Nothing was found to remove, so nothing may be removed.
    let created = path.clone();
    remove_with(
        &ChromeControlConfig::default(),
        &path,
        br#"{"a":1}"#,
        move || {
            std::fs::write(&created, br#"{"b":2}"#).unwrap();
        },
    )
    .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), br#"{"b":2}"#);
    let _ = std::fs::remove_dir_all(&dir);
}
