//! The final by-name step of `place_verified` must act on the entry that was checked, not on
//! whatever the name holds when the call runs (a program changing the folder in between).

use super::{BEFORE_FINAL_RENAME, place_verified, stat_entry};
#[cfg(target_os = "linux")]
use super::{BEFORE_FINAL_UNLINK, open_held_file};
use std::ffi::OsStr;
use std::path::Path;

fn fixture() -> (tempfile::TempDir, cap_std::fs::Dir) {
    let guard = tempfile::tempdir().expect("tempdir");
    let dir = cap_std::fs::Dir::open_ambient_dir(guard.path(), cap_std::ambient_authority())
        .expect("open dir");
    std::fs::write(guard.path().join("tmp"), b"checked").expect("write tmp");
    (guard, dir)
}

/// Another program replaces `name` with a different file (rename over it, as editors do).
fn swap_in_stranger(root: &Path, name: &str) {
    std::fs::write(root.join("stranger-src"), b"stranger").expect("write stranger");
    std::fs::rename(root.join("stranger-src"), root.join(name)).expect("swap");
}

#[test]
fn name_rename_after_a_swap_leaves_the_other_file_where_it_was() {
    let (guard, dir) = fixture();
    let expected = stat_entry(&dir, OsStr::new("tmp")).expect("stat");
    let root = guard.path().to_path_buf();
    BEFORE_FINAL_RENAME.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || swap_in_stranger(&root, "tmp")));
    });
    // No handle: Linux without a link route, and macOS, end in the by-name rename.
    let result = place_verified(&dir, None, &expected, OsStr::new("tmp"), OsStr::new("dest"));
    assert!(result.is_err(), "swapped file must be refused: {result:?}");
    assert!(!guard.path().join("dest").exists(), "stranger was placed");
    assert_eq!(
        std::fs::read(guard.path().join("tmp")).ok().as_deref(),
        Some(&b"stranger"[..]),
        "stranger must be back under its own name"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn source_cleanup_after_a_swap_keeps_the_other_file() {
    let (guard, dir) = fixture();
    let handle = open_held_file(&dir, OsStr::new("tmp")).expect("open");
    let expected = stat_entry(&dir, OsStr::new("tmp")).expect("stat");
    let root = guard.path().to_path_buf();
    BEFORE_FINAL_UNLINK.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || swap_in_stranger(&root, "tmp")));
    });
    let _ = place_verified(
        &dir,
        Some(&handle),
        &expected,
        OsStr::new("tmp"),
        OsStr::new("dest"),
    );
    assert_eq!(
        std::fs::read(guard.path().join("dest")).ok().as_deref(),
        Some(&b"checked"[..]),
        "the checked file is what got placed"
    );
    assert_eq!(
        std::fs::read(guard.path().join("tmp")).ok().as_deref(),
        Some(&b"stranger"[..]),
        "the other file must not be removed"
    );
}

/// Occupies `.vw-revert-aside-<pid>-<n>` for `0..count` with a file that is not ours, so that
/// whatever order the source cleanup tries its aside names in, its first `count` tries collide.
#[cfg(target_os = "linux")]
fn occupy_aside_names(root: &Path, count: u32) {
    for n in 0..count {
        std::fs::write(
            root.join(format!(".vw-revert-aside-{}-{n}", std::process::id())),
            format!("not ours {n}"),
        )
        .expect("occupy aside name");
    }
}

#[cfg(target_os = "linux")]
fn aside_entries(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .expect("read dir")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(".vw-revert-aside-"))
        .collect();
    names.sort();
    names
}

/// A project file (or an aside left by an earlier stop) at the generated aside name must not
/// stop the placement: the cleanup takes the next free name and never touches the other file.
#[cfg(target_os = "linux")]
#[test]
fn occupied_aside_names_are_skipped_and_left_untouched() {
    const OCCUPIED: u32 = 32;
    let (guard, dir) = fixture();
    occupy_aside_names(guard.path(), OCCUPIED);
    let handle = open_held_file(&dir, OsStr::new("tmp")).expect("open");
    let expected = stat_entry(&dir, OsStr::new("tmp")).expect("stat");
    let result = place_verified(
        &dir,
        Some(&handle),
        &expected,
        OsStr::new("tmp"),
        OsStr::new("dest"),
    );
    assert!(result.is_ok(), "placement must go through: {result:?}");
    assert_eq!(
        std::fs::read(guard.path().join("dest")).ok().as_deref(),
        Some(&b"checked"[..])
    );
    assert!(
        !guard.path().join("tmp").exists(),
        "source name must be gone"
    );
    for n in 0..OCCUPIED {
        let path = guard
            .path()
            .join(format!(".vw-revert-aside-{}-{n}", std::process::id()));
        assert_eq!(
            std::fs::read(path).ok(),
            Some(format!("not ours {n}").into_bytes()),
            "the other file at aside name {n} must stay as it was"
        );
    }
    assert_eq!(
        aside_entries(guard.path()).len(),
        OCCUPIED as usize,
        "no aside name of ours may be left behind"
    );
}

/// When no aside name can be used at all, the link to `dest` already exists. That must never be
/// reported as `AlreadyExists` ("nothing was placed"): a caller reads that as permission to drop
/// its record and try again, which would leave the new link unrecorded.
#[cfg(target_os = "linux")]
#[test]
fn error_after_the_link_is_not_reported_as_no_placement() {
    use std::os::unix::fs::MetadataExt as _;
    // More names than any retry bound the cleanup may use.
    const OCCUPIED: u32 = 256;
    let (guard, dir) = fixture();
    occupy_aside_names(guard.path(), OCCUPIED);
    let handle = open_held_file(&dir, OsStr::new("tmp")).expect("open");
    let expected = stat_entry(&dir, OsStr::new("tmp")).expect("stat");
    let result = place_verified(
        &dir,
        Some(&handle),
        &expected,
        OsStr::new("tmp"),
        OsStr::new("dest"),
    );
    let Err(error) = result else {
        panic!("every aside name is taken, so the cleanup cannot finish");
    };
    assert_ne!(
        error.kind(),
        std::io::ErrorKind::AlreadyExists,
        "the link to dest exists: {error:?}"
    );
    // Whatever was placed is exactly the checked file, and the source is untouched.
    let source = std::fs::metadata(guard.path().join("tmp")).expect("source must remain");
    assert_eq!(
        std::fs::read(guard.path().join("tmp")).ok().as_deref(),
        Some(&b"checked"[..])
    );
    if let Ok(placed) = std::fs::metadata(guard.path().join("dest")) {
        assert_eq!(placed.ino(), source.ino(), "dest must be the checked file");
    }
    assert_eq!(aside_entries(guard.path()).len(), OCCUPIED as usize);
}
