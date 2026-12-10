//! Revert never removes a temporary file when a write or a placement fails: it keeps the entry.
//!
//! After Revert's creating handle is closed, a person or an agent can edit the temporary file in place, give its
//! name to another file or link, or add a hard link to it. No check can bind a later removal to what Revert
//! created, so a failed write or placement leaves the entry where it is. These tests run on every platform;
//! the changes are made through the `AFTER_FILL_FAILED` and `BEFORE_TEMP_PLACED` seams.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cap_std::fs::Dir;

use super::{
    AFTER_FILL_FAILED, BEFORE_TEMP_PLACED, CheckedRoot, FAIL_FILL, TempNameHook, write_after_check,
    write_new,
};
use crate::ChangesError;

static NEXT: AtomicU64 = AtomicU64::new(0);
const NAME: &str = ".vw-revert-4242-1.tmp";
const PERSON: &[u8] = b"the person's own file";

struct Fixture {
    base: PathBuf,
    folder: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "vw-failed-fill-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let folder = base.join("dir");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("file"), b"inside").unwrap();
        Self { base, folder }
    }

    fn dir(&self) -> Dir {
        Dir::open_ambient_dir(&self.folder, cap_std::ambient_authority()).unwrap()
    }

    /// The folder as a checked root: `dir/file` is the target of `write_after_check`.
    fn root(&self) -> CheckedRoot {
        #[cfg(windows)]
        let handle = vw_platform::final_path::open_metadata(&self.base).unwrap();
        #[cfg(not(windows))]
        let handle = std::fs::File::open(&self.base).unwrap();
        let (identity, _) = vw_platform::final_path::identity(&handle).unwrap();
        CheckedRoot::open(&self.base, identity.components()).unwrap()
    }

    /// Every entry name in the folder, sorted.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// Makes the write step fail for the life of the guard, then restores it even when a test panics.
struct FailFill;

impl FailFill {
    fn on() -> Self {
        FAIL_FILL.with(|flag| flag.set(true));
        Self
    }
}

impl Drop for FailFill {
    fn drop(&mut self) {
        FAIL_FILL.with(|flag| flag.set(false));
    }
}

/// Moves Revert's entry out of the way (so what is put at the name has another identity) and runs `put`,
/// when the seam `slot` fires.
fn swap_in(
    slot: &'static std::thread::LocalKey<TempNameHook>,
    folder: &Path,
    put: impl FnOnce(&Path) + 'static,
) {
    let folder = folder.to_path_buf();
    slot.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |name| {
            std::fs::rename(folder.join(name), folder.join("moved-away")).unwrap();
            put(&folder.join(name));
        }));
    });
}

/// Appends `bytes` to the entry at the temporary name in place (same file, same identity) when the seam fires.
fn edit_in_place(
    slot: &'static std::thread::LocalKey<TempNameHook>,
    folder: &Path,
    bytes: &'static [u8],
) {
    use std::io::Write as _;
    let folder = folder.to_path_buf();
    slot.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |name| {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(folder.join(name))
                .unwrap();
            file.write_all(bytes).unwrap();
        }));
    });
}

/// Gives the temporary name a second hard link and re-creates the name from it: the entry at the name is
/// the very file Revert created (same identity), but it is no longer only Revert's.
fn relink(slot: &'static std::thread::LocalKey<TempNameHook>, folder: &Path) {
    let folder = folder.to_path_buf();
    slot.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |name| {
            std::fs::hard_link(folder.join(name), folder.join("second-name")).unwrap();
            std::fs::remove_file(folder.join(name)).unwrap();
            std::fs::hard_link(folder.join("second-name"), folder.join(name)).unwrap();
        }));
    });
}

/// The entries Revert left behind (temporary names), sorted.
fn kept_temps(f: &Fixture) -> Vec<String> {
    f.names()
        .into_iter()
        .filter(|name| name.starts_with(".vw-revert-"))
        .collect()
}

#[test]
fn a_failed_fill_keeps_the_temporary_file_it_created() {
    let f = Fixture::new();
    let _fail = FailFill::on();
    let result = write_new(&f.dir(), NAME, b"replacement", false);
    assert!(result.is_err());
    assert_eq!(
        f.names(),
        vec![NAME.to_string(), "file".to_string()],
        "a failed fill leaves the entry in place"
    );
}

#[test]
fn a_failed_fill_keeps_a_temporary_file_that_was_edited_in_place() {
    let f = Fixture::new();
    edit_in_place(&AFTER_FILL_FAILED, &f.folder, PERSON);
    let _fail = FailFill::on();
    let result = write_new(&f.dir(), NAME, b"replacement", false);
    assert!(result.is_err());
    let kept = std::fs::read(f.folder.join(NAME))
        .unwrap_or_else(|e| panic!("an edited temporary file was removed: {e}"));
    assert_eq!(kept, PERSON);
}

#[test]
fn a_failed_fill_keeps_a_temporary_name_that_gained_a_hard_link() {
    let f = Fixture::new();
    relink(&AFTER_FILL_FAILED, &f.folder);
    let _fail = FailFill::on();
    let result = write_new(&f.dir(), NAME, b"replacement", false);
    assert!(result.is_err());
    assert!(
        std::fs::symlink_metadata(f.folder.join(NAME)).is_ok(),
        "the entry at the temporary name was removed"
    );
    assert!(f.folder.join("second-name").exists());
}

#[test]
fn a_failed_fill_keeps_a_file_that_replaced_the_temporary_name() {
    let f = Fixture::new();
    swap_in(&AFTER_FILL_FAILED, &f.folder, |at| {
        std::fs::write(at, PERSON).unwrap();
    });
    let _fail = FailFill::on();
    let result = write_new(&f.dir(), NAME, b"replacement", false);
    assert!(result.is_err());
    let kept = std::fs::read(f.folder.join(NAME))
        .unwrap_or_else(|e| panic!("a file Revert did not create was removed: {e}"));
    assert_eq!(kept, PERSON);
    assert_eq!(std::fs::read(f.folder.join("file")).unwrap(), b"inside");
}

#[cfg(unix)]
#[test]
fn a_failed_fill_keeps_a_link_that_replaced_the_temporary_name() {
    let f = Fixture::new();
    swap_in(&AFTER_FILL_FAILED, &f.folder, |at| {
        std::os::unix::fs::symlink("file", at).unwrap();
    });
    let _fail = FailFill::on();
    let result = write_new(&f.dir(), NAME, b"replacement", false);
    assert!(result.is_err());
    let kept = std::fs::symlink_metadata(f.folder.join(NAME))
        .unwrap_or_else(|e| panic!("a link Revert did not create was removed: {e}"));
    assert!(kept.file_type().is_symlink());
    assert_eq!(
        std::fs::read_link(f.folder.join(NAME)).unwrap(),
        Path::new("file")
    );
    assert_eq!(std::fs::read(f.folder.join("file")).unwrap(), b"inside");
}

/// Revert placing a file at `dir/file` without replacing: the name is occupied, so the placement fails.
fn failed_placement(f: &Fixture) {
    let result = write_after_check(
        &f.root(),
        b"dir/file",
        b"replacement",
        "100644",
        true,
        || {},
    );
    assert!(
        result.is_err(),
        "the occupied target must refuse the placement"
    );
}

#[test]
fn a_failed_placement_keeps_the_temporary_file_it_created() {
    let f = Fixture::new();
    failed_placement(&f);
    let kept = kept_temps(&f);
    assert_eq!(
        kept.len(),
        1,
        "a failed placement leaves the entry in place"
    );
    assert_eq!(
        std::fs::read(f.folder.join(&kept[0])).unwrap(),
        b"replacement"
    );
    assert_eq!(std::fs::read(f.folder.join("file")).unwrap(), b"inside");
}

#[test]
fn a_failed_placement_keeps_a_temporary_file_that_was_edited_in_place() {
    let f = Fixture::new();
    edit_in_place(&BEFORE_TEMP_PLACED, &f.folder, PERSON);
    failed_placement(&f);
    let kept = kept_temps(&f);
    assert_eq!(kept.len(), 1, "the edited temporary file was removed");
    let mut expected = b"replacement".to_vec();
    expected.extend_from_slice(PERSON);
    assert_eq!(std::fs::read(f.folder.join(&kept[0])).unwrap(), expected);
}

#[test]
fn a_failed_placement_keeps_a_file_that_replaced_the_temporary_name() {
    let f = Fixture::new();
    swap_in(&BEFORE_TEMP_PLACED, &f.folder, |at| {
        std::fs::write(at, PERSON).unwrap();
    });
    failed_placement(&f);
    let kept = kept_temps(&f);
    assert_eq!(
        kept.len(),
        1,
        "the person's file at the temporary name was removed"
    );
    assert_eq!(std::fs::read(f.folder.join(&kept[0])).unwrap(), PERSON);
    assert_eq!(std::fs::read(f.folder.join("file")).unwrap(), b"inside");
}

/// Revert restoring the missing file `dir/new`: the target is free, so only the temporary entry decides the outcome.
fn place_new(f: &Fixture, bytes: &[u8], mode: &str) -> Result<(), ChangesError> {
    write_after_check(&f.root(), b"dir/new", bytes, mode, true, || {})
}

/// Revert stopped as a stale action and placed nothing at the target.
fn assert_not_placed(f: &Fixture, result: &Result<(), ChangesError>) {
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "Revert must stop: {result:?}"
    );
    assert!(
        std::fs::symlink_metadata(f.folder.join("new")).is_err(),
        "an entry was moved to the target"
    );
}

#[test]
fn a_placement_of_the_entry_revert_created_works_and_leaves_no_temporary_file() {
    let f = Fixture::new();
    place_new(&f, b"replacement", "100644").unwrap();
    assert_eq!(std::fs::read(f.folder.join("new")).unwrap(), b"replacement");
    assert_eq!(kept_temps(&f), Vec::<String>::new());
}

#[test]
fn a_placement_of_a_replaced_temporary_name_aborts_and_keeps_both_files() {
    let f = Fixture::new();
    swap_in(&BEFORE_TEMP_PLACED, &f.folder, |at| {
        std::fs::write(at, PERSON).unwrap();
    });
    let result = place_new(&f, b"replacement", "100644");
    assert_not_placed(&f, &result);
    let kept = kept_temps(&f);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(std::fs::read(f.folder.join(&kept[0])).unwrap(), PERSON);
    assert_eq!(
        std::fs::read(f.folder.join("moved-away")).unwrap(),
        b"replacement"
    );
}

#[test]
fn a_placement_of_a_temporary_file_edited_in_place_aborts_and_keeps_it() {
    let f = Fixture::new();
    edit_in_place(&BEFORE_TEMP_PLACED, &f.folder, PERSON);
    let result = place_new(&f, b"replacement", "100644");
    assert_not_placed(&f, &result);
    let kept = kept_temps(&f);
    assert_eq!(kept.len(), 1, "{kept:?}");
    let mut expected = b"replacement".to_vec();
    expected.extend_from_slice(PERSON);
    assert_eq!(std::fs::read(f.folder.join(&kept[0])).unwrap(), expected);
}

#[test]
fn a_placement_of_a_temporary_name_that_gained_a_hard_link_aborts_and_keeps_it() {
    let f = Fixture::new();
    relink(&BEFORE_TEMP_PLACED, &f.folder);
    let result = place_new(&f, b"replacement", "100644");
    assert_not_placed(&f, &result);
    assert_eq!(kept_temps(&f).len(), 1);
    assert!(f.folder.join("second-name").exists());
}

#[cfg(unix)]
#[test]
fn a_placement_of_a_replaced_temporary_link_aborts_and_keeps_it() {
    let f = Fixture::new();
    swap_in(&BEFORE_TEMP_PLACED, &f.folder, |at| {
        std::os::unix::fs::symlink("elsewhere", at).unwrap();
    });
    let result = place_new(&f, b"file", "120000");
    assert_not_placed(&f, &result);
    let kept = kept_temps(&f);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(
        std::fs::read_link(f.folder.join(&kept[0])).unwrap(),
        Path::new("elsewhere")
    );
}
