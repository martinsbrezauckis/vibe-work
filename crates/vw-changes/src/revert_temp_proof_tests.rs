//! Revert places its temporary file only while it still is the entry Revert created holding the bytes it wrote.
//!
//! A person or an agent can replace the temporary name, edit the file in place or add a hard link to it
//! between the creation and the placement. Revert then stops without moving anything into place: the
//! person's original file is restored, and every file stays where it is. Runs on every platform; the
//! symlink cases are Unix only.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Baseline, ChangesError, SessionDir, Target};

static NEXT: AtomicU64 = AtomicU64::new(0);
const EDITED: &[u8] = b"edited by the person\n";
const PERSON: &[u8] = b"the person's own file\n";

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

struct Fixture {
    base: PathBuf,
    repo: PathBuf,
    baseline: Baseline,
}

impl Fixture {
    fn new() -> Self {
        Self::build(false)
    }

    /// A repository that also tracks the symlink `link` -> `a`.
    #[cfg(unix)]
    fn with_symlink() -> Self {
        Self::build(true)
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    fn build(symlink: bool) -> Self {
        let base = std::env::temp_dir().join(format!(
            "vw-temp-proof-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = base.join("repo");
        let data = base.join("data");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.name", "Example"]);
        git(&repo, &["config", "user.email", "example@example.test"]);
        std::fs::write(repo.join("mod.txt"), b"old\n").unwrap();
        #[cfg(unix)]
        if symlink {
            std::fs::write(repo.join("a"), b"a\n").unwrap();
            std::fs::write(repo.join("b"), b"b\n").unwrap();
            std::os::unix::fs::symlink("a", repo.join("link")).unwrap();
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "Start"]);
        crate::prepare_root(&data).unwrap();
        let info = crate::discover(&repo).unwrap().unwrap();
        let session = SessionDir::open(&data, "s").unwrap();
        let baseline = Baseline::take(info, session).unwrap();
        Self {
            base,
            repo,
            baseline,
        }
    }

    /// The temporary entries in the repository folder (the hold entries are not temporary entries).
    fn temps(&self) -> Vec<String> {
        temps_in(&self.repo)
    }

    fn revert(&self, path: &str) -> Result<(), ChangesError> {
        let diff = crate::refresh(&self.baseline).unwrap();
        let blob = diff.file(path).unwrap().blob.clone();
        crate::review::revert(
            &self.baseline,
            &Target::File {
                path: path.into(),
                blob,
            },
            &[],
        )
        .map(|_| ())
    }

    /// The person edits `mod.txt`, so Revert has something to put back.
    fn edit_mod(&self) {
        std::fs::write(self.repo.join("mod.txt"), EDITED).unwrap();
    }

    fn mod_txt(&self) -> Vec<u8> {
        std::fs::read(self.repo.join("mod.txt")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn temps_in(folder: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".vw-revert-") && !n.starts_with(".vw-revert-hold-"))
        .collect();
    found.sort();
    found
}

/// Runs `action(folder, temporary name)` once, when Revert reaches the seam `slot`.
fn at_seam(
    slot: &'static std::thread::LocalKey<crate::files::WriteCheckHook>,
    action: impl FnOnce(&Path, &str) + 'static,
) {
    slot.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |target| {
            let folder = target.parent().unwrap().to_path_buf();
            let temps = temps_in(&folder);
            assert_eq!(temps.len(), 1, "one temporary entry at the seam: {temps:?}");
            action(&folder, &temps[0]);
        }));
    });
}

/// Moves Revert's entry out of the way (another identity at the name) and puts the person's file there.
fn replace_with_person_file(folder: &Path, name: &str) {
    std::fs::rename(folder.join(name), folder.join("moved-away")).unwrap();
    std::fs::write(folder.join(name), PERSON).unwrap();
}

/// Appends to the entry in place: the same file, the same identity, other bytes.
fn edit_in_place(folder: &Path, name: &str) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(folder.join(name))
        .unwrap();
    file.write_all(PERSON).unwrap();
}

/// Gives the name a second hard link and re-creates the name from it: the same file, no longer only Revert's.
fn add_hard_link(folder: &Path, name: &str) {
    std::fs::hard_link(folder.join(name), folder.join("second-name")).unwrap();
    std::fs::remove_file(folder.join(name)).unwrap();
    std::fs::hard_link(folder.join("second-name"), folder.join(name)).unwrap();
}

/// Revert failed as a stale action, nothing was moved into place, and the person's own bytes are still at
/// `mod.txt`: the original is back from its hold.
fn assert_aborted(f: &Fixture, result: &Result<(), ChangesError>) {
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "Revert must stop: {result:?}"
    );
    assert_eq!(f.mod_txt(), EDITED, "the person's file was changed");
    let holds: Vec<_> = std::fs::read_dir(&f.repo)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".vw-revert-hold-")
        })
        .collect();
    assert!(holds.is_empty(), "the original must be back from its hold");
}

#[test]
fn a_temporary_name_replaced_before_it_is_reopened_aborts_the_revert() {
    let f = Fixture::new();
    f.edit_mod();
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, |folder, name| {
        replace_with_person_file(folder, name);
    });
    let result = f.revert("mod.txt");
    assert_aborted(&f, &result);
    let kept = f.temps();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(std::fs::read(f.repo.join(&kept[0])).unwrap(), PERSON);
    assert_eq!(std::fs::read(f.repo.join("moved-away")).unwrap(), b"old\n");
}

#[test]
fn a_temporary_file_edited_in_place_before_it_is_reopened_aborts_the_revert() {
    let f = Fixture::new();
    f.edit_mod();
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, |folder, name| {
        edit_in_place(folder, name);
    });
    let result = f.revert("mod.txt");
    assert_aborted(&f, &result);
    let kept = f.temps();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let mut expected = b"old\n".to_vec();
    expected.extend_from_slice(PERSON);
    assert_eq!(std::fs::read(f.repo.join(&kept[0])).unwrap(), expected);
}

#[test]
fn a_temporary_name_that_gained_a_hard_link_before_it_is_reopened_aborts_the_revert() {
    let f = Fixture::new();
    f.edit_mod();
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, |folder, name| {
        add_hard_link(folder, name);
    });
    let result = f.revert("mod.txt");
    assert_aborted(&f, &result);
    assert_eq!(f.temps().len(), 1);
    assert!(f.repo.join("second-name").exists());
}

// Between the hold and the placement Revert keeps its temporary file open. On Unix a person can still
// replace or edit it (these two tests); on Windows the open handle refuses both (the test after them).
#[cfg(unix)]
#[test]
fn a_temporary_name_replaced_between_the_hold_and_the_placement_aborts_the_revert() {
    let f = Fixture::new();
    f.edit_mod();
    at_seam(&crate::files::AFTER_VERIFY_CHECK, |folder, name| {
        replace_with_person_file(folder, name);
    });
    let result = f.revert("mod.txt");
    // The original is restored from its hold by the existing error path; the replacement is kept.
    assert!(result.is_err(), "Revert must stop: {result:?}");
    assert_eq!(f.mod_txt(), EDITED, "the person's file was changed");
    let kept = f.temps();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(std::fs::read(f.repo.join(&kept[0])).unwrap(), PERSON);
}

#[cfg(unix)]
#[test]
fn a_temporary_file_edited_in_place_between_the_hold_and_the_placement_aborts_the_revert() {
    let f = Fixture::new();
    f.edit_mod();
    at_seam(&crate::files::AFTER_VERIFY_CHECK, |folder, name| {
        edit_in_place(folder, name);
    });
    let result = f.revert("mod.txt");
    assert!(result.is_err(), "Revert must stop: {result:?}");
    assert_eq!(f.mod_txt(), EDITED, "the person's file was changed");
    let kept = f.temps();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let mut expected = b"old\n".to_vec();
    expected.extend_from_slice(PERSON);
    assert_eq!(std::fs::read(f.repo.join(&kept[0])).unwrap(), expected);
}

#[cfg(windows)]
#[test]
fn on_windows_the_open_temporary_file_cannot_be_replaced_or_edited_before_the_placement() {
    use std::cell::Cell;
    use std::rc::Rc;

    let f = Fixture::new();
    f.edit_mod();
    let refused = Rc::new(Cell::new((false, false)));
    let seen = Rc::clone(&refused);
    at_seam(&crate::files::AFTER_VERIFY_CHECK, move |folder, name| {
        let renamed = std::fs::rename(folder.join(name), folder.join("moved-away")).is_err();
        let edited = std::fs::OpenOptions::new()
            .append(true)
            .open(folder.join(name))
            .is_err();
        seen.set((renamed, edited));
    });
    // Nothing could change, so Revert completes.
    f.revert("mod.txt").unwrap();
    assert_eq!(
        refused.get(),
        (true, true),
        "Windows must refuse to move or edit the open temporary file"
    );
    assert_eq!(f.mod_txt(), b"old\n");
    assert_eq!(f.temps(), Vec::<String>::new());
}

#[test]
fn a_normal_revert_still_works_and_leaves_no_temporary_file() {
    let f = Fixture::new();
    f.edit_mod();
    f.revert("mod.txt").unwrap();
    assert_eq!(f.mod_txt(), b"old\n");
    assert_eq!(f.temps(), Vec::<String>::new());
    let left: Vec<_> = std::fs::read_dir(&f.repo)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".vw-revert-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[cfg(unix)]
#[test]
fn a_temporary_link_replaced_before_it_is_checked_aborts_the_revert() {
    let f = Fixture::with_symlink();
    // The person retargeted `link` from `a` to `b`; Revert restores `a`.
    std::fs::remove_file(f.repo.join("link")).unwrap();
    std::os::unix::fs::symlink("b", f.repo.join("link")).unwrap();
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, |folder, name| {
        // Another link, another target, at Revert's temporary name.
        std::fs::remove_file(folder.join(name)).unwrap();
        std::os::unix::fs::symlink("elsewhere", folder.join(name)).unwrap();
    });
    let result = f.revert("link");
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "Revert must stop: {result:?}"
    );
    assert_eq!(
        std::fs::read_link(f.repo.join("link")).unwrap(),
        Path::new("b"),
        "the person's retargeted link was changed"
    );
    let kept = f.temps();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(
        std::fs::read_link(f.repo.join(&kept[0])).unwrap(),
        Path::new("elsewhere")
    );
}

/// The log lines that name the temporary entry `name` (so a refusal that leaves it behind can be found).
fn logged_for(events: &[String], name: &str) -> usize {
    events.iter().filter(|line| line.contains(name)).count()
}

#[test]
fn a_temporary_file_that_cannot_be_reopened_is_logged_by_name() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let f = Fixture::new();
    f.edit_mod();
    let name = Rc::new(RefCell::new(String::new()));
    let seen = Rc::clone(&name);
    // The entry vanishes between the creation and the reopen: the reopen fails with an I/O error.
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, move |folder, temp| {
        seen.borrow_mut().push_str(temp);
        std::fs::remove_file(folder.join(temp)).unwrap();
    });
    let (result, events) = crate::test_logs::capture(|| f.revert("mod.txt"));
    assert!(result.is_err(), "Revert must stop: {result:?}");
    assert_eq!(f.mod_txt(), EDITED, "the person's file was changed");
    let name = name.borrow().clone();
    assert_eq!(logged_for(&events, &name), 1, "{events:?}");
}

#[cfg(unix)]
#[test]
fn a_temporary_file_that_cannot_be_opened_stays_and_is_logged_by_name() {
    use std::os::unix::fs::PermissionsExt as _;

    let f = Fixture::new();
    f.edit_mod();
    // Mode 000 after the creation: the reopen is refused, the entry stays.
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, |folder, temp| {
        std::fs::set_permissions(folder.join(temp), std::fs::Permissions::from_mode(0o000))
            .unwrap();
    });
    let (result, events) = crate::test_logs::capture(|| f.revert("mod.txt"));
    let kept = f.temps();
    assert_eq!(kept.len(), 1, "{kept:?}");
    std::fs::set_permissions(
        f.repo.join(&kept[0]),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    if result.is_ok() {
        // Running as root: the open is not refused. Nothing to assert about a refusal here.
        crate::not_run::not_run!("needs a user whose open of a mode 000 file is refused, not root");
        return;
    }
    assert_eq!(f.mod_txt(), EDITED, "the person's file was changed");
    assert_eq!(logged_for(&events, &kept[0]), 1, "{events:?}");
}

#[cfg(unix)]
#[test]
fn a_temporary_link_whose_metadata_cannot_be_read_is_logged_by_name() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let f = Fixture::with_symlink();
    std::fs::remove_file(f.repo.join("link")).unwrap();
    std::os::unix::fs::symlink("b", f.repo.join("link")).unwrap();
    let name = Rc::new(RefCell::new(String::new()));
    let seen = Rc::clone(&name);
    // The link vanishes between the creation and the first read of its metadata.
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, move |folder, temp| {
        seen.borrow_mut().push_str(temp);
        std::fs::remove_file(folder.join(temp)).unwrap();
    });
    let (result, events) = crate::test_logs::capture(|| f.revert("link"));
    assert!(result.is_err(), "Revert must stop: {result:?}");
    let name = name.borrow().clone();
    assert_eq!(logged_for(&events, &name), 1, "{events:?}");
}

#[test]
fn a_refusal_of_a_replaced_temporary_name_is_logged_without_calling_it_reverts_own() {
    let f = Fixture::new();
    f.edit_mod();
    at_seam(&crate::files::AFTER_TEMP_WRITTEN, |folder, name| {
        replace_with_person_file(folder, name);
    });
    let (result, events) = crate::test_logs::capture(|| f.revert("mod.txt"));
    assert_aborted(&f, &result);
    let kept = f.temps();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(logged_for(&events, &kept[0]), 1, "{events:?}");
    // The entry at the name is a person's file here: the log must not call it Revert's.
    assert!(
        events
            .iter()
            .all(|line| !line.contains("its temporary file")),
        "{events:?}"
    );
}
