//! Reverting a rename of a file that is older than the review, and the content check just before a write.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use super::{Target, revert_hooked};
use crate::{Baseline, ChangesError, ContentKind, Diff, FileStatus, MAX_COMPARE_BYTES, SessionDir};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    repo: PathBuf,
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn set_time(path: &Path, time: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

fn an_hour_ago() -> SystemTime {
    SystemTime::now() - Duration::from_secs(3600)
}

impl Fixture {
    /// A repository whose first commit holds `files`; the names in `aged` were last written an hour ago.
    /// The baseline is taken right after.
    fn new(files: &[(&str, &[u8])], aged: &[&str]) -> (Self, Baseline) {
        let base = std::env::temp_dir().join(format!(
            "vw-rename-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.name", "Example"]);
        git(&repo, &["config", "user.email", "example@example.test"]);
        for (name, bytes) in files {
            if let Some(folder) = Path::new(name).parent() {
                std::fs::create_dir_all(repo.join(folder)).unwrap();
            }
            std::fs::write(repo.join(name), bytes).unwrap();
            git(&repo, &["add", name]);
        }
        git(&repo, &["commit", "-qm", "Start"]);
        for name in aged {
            set_time(&repo.join(name), an_hour_ago());
        }
        let data = base.join("data");
        crate::prepare_root(&data).unwrap();
        let baseline = Baseline::take(
            crate::discover(&repo).unwrap().unwrap(),
            SessionDir::open(&data, "s").unwrap(),
        )
        .unwrap();
        (Self { base, repo }, baseline)
    }
    fn text(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.repo.join(name)).ok()
    }
    fn exists(&self, name: &str) -> bool {
        self.repo.join(name).exists()
    }
    fn mv(&self, from: &str, to: &str) {
        std::fs::rename(self.repo.join(from), self.repo.join(to)).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn names(named: &[&str]) -> Vec<String> {
    named.iter().map(|n| (*n).to_owned()).collect()
}

fn revert_all(
    baseline: &Baseline,
    named: &[&str],
    hook: impl FnOnce(),
) -> Result<Diff, ChangesError> {
    let fingerprint = crate::refresh(baseline).unwrap().fingerprint;
    revert_hooked(
        baseline,
        &Target::All { fingerprint },
        &names(named),
        false,
        hook,
    )
}

fn revert_row(
    baseline: &Baseline,
    path: &str,
    named: &[&str],
    hook: impl FnOnce(),
) -> Result<Diff, ChangesError> {
    let blob = crate::refresh(baseline)
        .unwrap()
        .file(path)
        .unwrap()
        .blob
        .clone();
    revert_hooked(
        baseline,
        &Target::File {
            path: path.to_owned(),
            blob,
        },
        &names(named),
        false,
        hook,
    )
}

fn row(baseline: &Baseline, path: &str) -> crate::FileChange {
    crate::refresh(baseline)
        .unwrap()
        .file(path)
        .unwrap_or_else(|| panic!("{path} is not listed"))
        .clone()
}

const NOTES: &[u8] = b"kept in git\n";

/// The new name of the rename holds other bytes of the same length and the old modified time again.
fn swap_same_length(f: &Fixture, name: &str) -> impl FnOnce() {
    let path = f.repo.join(name);
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    move || {
        std::fs::write(&path, b"kept in g1t\n").unwrap();
        set_time(&path, time);
    }
}

#[test]
fn an_older_file_renamed_by_the_chat_is_restored_by_revert_on_the_row() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    let moved = row(&baseline, "moved.txt");
    assert_eq!(moved.status, FileStatus::Renamed);
    assert!(!moved.kept_on_revert);
    // The deletion of the new name has to be named first: nothing changes without it.
    let unnamed = revert_row(&baseline, "moved.txt", &[], || {});
    assert!(
        matches!(unnamed, Err(ChangesError::ConfirmDeletes { .. })),
        "{unnamed:?}"
    );
    assert!(f.exists("moved.txt") && !f.exists("notes.txt"));
    let done = revert_row(&baseline, "moved.txt", &["moved.txt"], || {});
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(f.text("notes.txt").as_deref(), Some("kept in git\n"));
    assert!(!f.exists("moved.txt"));
}

#[test]
fn an_older_file_renamed_by_the_chat_is_restored_by_revert_all() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    let unnamed = revert_all(&baseline, &[], || {});
    assert!(
        matches!(unnamed, Err(ChangesError::ConfirmDeletes { .. })),
        "{unnamed:?}"
    );
    assert!(f.exists("moved.txt") && !f.exists("notes.txt"));
    let done = revert_all(&baseline, &["moved.txt"], || {});
    assert!(done.as_ref().is_ok_and(|d| d.files.is_empty()), "{done:?}");
    assert_eq!(f.text("notes.txt").as_deref(), Some("kept in git\n"));
    assert!(!f.exists("moved.txt"));
}

/// The chat renames the file and then edits it: git shows the old file deleted and a new file added.
#[test]
fn a_rename_with_an_edit_afterwards_restores_the_old_file_and_removes_the_new_one_when_named() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    std::fs::write(f.repo.join("moved.txt"), "edited by the chat\n").unwrap();
    assert_eq!(row(&baseline, "notes.txt").status, FileStatus::Deleted);
    let added = row(&baseline, "moved.txt");
    assert_eq!(added.status, FileStatus::Added);
    // The edit wrote the file just now: it is the chat's file, removable once it is named.
    assert!(!added.kept_on_revert);
    let unnamed = revert_all(&baseline, &[], || {});
    assert!(
        matches!(unnamed, Err(ChangesError::ConfirmDeletes { .. })),
        "{unnamed:?}"
    );
    assert!(f.exists("moved.txt") && !f.exists("notes.txt"));
    let done = revert_all(&baseline, &["moved.txt"], || {});
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(f.text("notes.txt").as_deref(), Some("kept in git\n"));
    assert!(!f.exists("moved.txt"));
}

/// The edited file keeps an old modified time (a tool that sets it back): it is kept, as any added file.
#[test]
fn a_rename_with_an_edit_and_an_old_time_restores_the_old_file_and_keeps_the_new_one() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    std::fs::write(f.repo.join("moved.txt"), "edited by the chat\n").unwrap();
    set_time(&f.repo.join("moved.txt"), an_hour_ago());
    let added = row(&baseline, "moved.txt");
    assert_eq!(added.status, FileStatus::Added);
    assert!(added.kept_on_revert);
    let done = revert_all(&baseline, &[], || {});
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(f.text("notes.txt").as_deref(), Some("kept in git\n"));
    assert_eq!(f.text("moved.txt").as_deref(), Some("edited by the chat\n"));
    let refused = revert_row(&baseline, "moved.txt", &["moved.txt"], || {});
    assert!(
        matches!(refused, Err(ChangesError::Refused(_))),
        "{refused:?}"
    );
    assert_eq!(f.text("moved.txt").as_deref(), Some("edited by the chat\n"));
}

#[test]
fn a_new_name_that_changed_after_the_diff_is_not_deleted_by_revert_on_the_row() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    let hook = swap_same_length(&f, "moved.txt");
    let result = revert_row(&baseline, "moved.txt", &["moved.txt"], hook);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Revert stopped after changing some files. The other files were not changed. Open Changes again to see what remains."
    );
    assert_eq!(f.text("moved.txt").as_deref(), Some("kept in g1t\n"));
    assert_eq!(f.text("notes.txt").as_deref(), Some("kept in git\n"));
}

#[test]
fn a_new_name_that_changed_after_the_diff_is_not_deleted_by_revert_all() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    let hook = swap_same_length(&f, "moved.txt");
    let result = revert_all(&baseline, &["moved.txt"], hook);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Revert stopped after changing some files. The other files were not changed. Open Changes again to see what remains."
    );
    assert_eq!(f.text("moved.txt").as_deref(), Some("kept in g1t\n"));
    assert_eq!(f.text("notes.txt").as_deref(), Some("kept in git\n"));
}

/// A binary file is re-read in full at the action (up to the comparison limit), so an older one that the chat
/// renamed is undone like a text file.
#[test]
fn an_older_binary_file_renamed_by_the_chat_is_restored_by_revert_on_the_row() {
    let (f, baseline) = Fixture::new(&[("data.bin", b"\0binary")], &["data.bin"]);
    f.mv("data.bin", "moved.bin");
    let moved = row(&baseline, "moved.bin");
    assert_eq!(moved.status, FileStatus::Renamed);
    assert_eq!(moved.content, ContentKind::Binary);
    assert!(!moved.kept_on_revert);
    let done = revert_row(&baseline, "moved.bin", &["moved.bin"], || {});
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(std::fs::read(f.repo.join("data.bin")).unwrap(), b"\0binary");
    assert!(!f.exists("moved.bin"));
}

/// Past the old 8 MiB re-read limit.
#[test]
fn an_older_large_binary_file_renamed_by_the_chat_is_restored_by_revert_all() {
    let bytes = vec![0_u8; 9 << 20];
    let (f, baseline) = Fixture::new(&[("data.bin", &bytes)], &["data.bin"]);
    f.mv("data.bin", "moved.bin");
    let moved = row(&baseline, "moved.bin");
    assert_eq!(moved.content, ContentKind::Binary);
    assert!(!moved.kept_on_revert);
    let unnamed = revert_all(&baseline, &[], || {});
    assert!(
        matches!(unnamed, Err(ChangesError::ConfirmDeletes { .. })),
        "{unnamed:?}"
    );
    assert!(f.exists("moved.bin") && !f.exists("data.bin"));
    let done = revert_all(&baseline, &["moved.bin"], || {});
    assert!(done.as_ref().is_ok_and(|d| d.files.is_empty()), "{done:?}");
    assert_eq!(std::fs::read(f.repo.join("data.bin")).unwrap(), bytes);
    assert!(!f.exists("moved.bin"));
}

/// The last byte of a file changes, its length and modified time stay.
fn flip_last_byte(path: PathBuf) -> impl FnOnce() {
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    move || {
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() = 2;
        std::fs::write(&path, &bytes).unwrap();
        set_time(&path, time);
    }
}

#[test]
fn a_large_binary_edit_that_keeps_length_and_mtime_is_not_overwritten() {
    let base = vec![0_u8; 9 << 20];
    let (f, baseline) = Fixture::new(&[("data.bin", &base)], &[]);
    let mut shown = base.clone();
    *shown.last_mut().unwrap() = 1;
    std::fs::write(f.repo.join("data.bin"), &shown).unwrap();
    let hook = flip_last_byte(f.repo.join("data.bin"));
    let result = revert_row(&baseline, "data.bin", &[], hook);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    let mut now = base;
    *now.last_mut().unwrap() = 2;
    assert_eq!(std::fs::read(f.repo.join("data.bin")).unwrap(), now);
}

#[test]
fn a_large_renamed_binary_that_changed_after_the_diff_is_not_deleted() {
    let base = vec![0_u8; 9 << 20];
    let (f, baseline) = Fixture::new(&[("data.bin", &base)], &["data.bin"]);
    f.mv("data.bin", "moved.bin");
    let hook = flip_last_byte(f.repo.join("moved.bin"));
    let result = revert_all(&baseline, &["moved.bin"], hook);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Revert stopped after changing some files. The other files were not changed. Open Changes again to see what remains."
    );
    assert_eq!(std::fs::read(f.repo.join("data.bin")).unwrap(), base);
    let mut now = base;
    *now.last_mut().unwrap() = 2;
    assert_eq!(std::fs::read(f.repo.join("moved.bin")).unwrap(), now);
}

#[test]
fn a_binary_file_grown_past_the_compare_limit_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("data.bin", b"\0base")], &[]);
    std::fs::write(f.repo.join("data.bin"), b"\0one!!").unwrap();
    let hook = grow_past_the_limit(f.repo.join("data.bin"));
    let result = revert_row(&baseline, "data.bin", &[], hook);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    let len = std::fs::metadata(f.repo.join("data.bin")).unwrap().len();
    assert_eq!(len, MAX_COMPARE_BYTES as u64 + 1);
}

#[test]
fn an_older_too_large_file_renamed_by_the_chat_stays_kept() {
    let big = "a line of text\n".repeat(5 << 16);
    let (f, baseline) = Fixture::new(&[("big.txt", big.as_bytes())], &["big.txt"]);
    f.mv("big.txt", "moved.txt");
    let moved = row(&baseline, "moved.txt");
    assert_eq!(moved.status, FileStatus::Renamed);
    assert_eq!(moved.content, ContentKind::TooLarge);
    assert!(moved.kept_on_revert);
    let done = revert_all(&baseline, &[], || {});
    assert!(done.is_ok(), "{done:?}");
    assert!(f.exists("moved.txt") && !f.exists("big.txt"));
}

/// A text file that grew past the re-read limit after the diff was made cannot be the version that was shown.
fn grow_past_the_limit(path: PathBuf) -> impl FnOnce() {
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    move || {
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(MAX_COMPARE_BYTES as u64 + 1).unwrap();
        file.set_modified(time).unwrap();
    }
}

#[test]
fn a_text_file_grown_past_the_compare_limit_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("Readme", b"before\n")], &[]);
    std::fs::write(f.repo.join("Readme"), "changed\n").unwrap();
    let hook = grow_past_the_limit(f.repo.join("Readme"));
    let result = revert_row(&baseline, "Readme", &[], hook);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    let len = std::fs::metadata(f.repo.join("Readme")).unwrap().len();
    assert_eq!(len, MAX_COMPARE_BYTES as u64 + 1);
}

#[test]
fn a_text_file_grown_past_the_compare_limit_is_not_deleted() {
    let (f, baseline) = Fixture::new(&[("a", b"a\n")], &[]);
    std::fs::write(f.repo.join("New"), "mine\n").unwrap();
    let hook = grow_past_the_limit(f.repo.join("New"));
    let result = revert_row(&baseline, "New", &["New"], hook);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    let len = std::fs::metadata(f.repo.join("New")).unwrap().len();
    assert_eq!(len, MAX_COMPARE_BYTES as u64 + 1);
}

/// The old name of an aged rename is taken again, with other bytes and an old time.
fn retake_old_name(f: &Fixture) -> impl FnOnce() + use<> {
    let path = f.repo.join("notes.txt");
    move || {
        std::fs::write(&path, "somebody else's notes\n").unwrap();
        set_time(&path, an_hour_ago());
    }
}

/// Before the diff the old name is not gone: nothing pairs, so the new name is an added file (older than the
/// review: kept) and the old name a changed file. The new name is refused on its row and skipped by Revert all.
#[test]
fn an_old_name_taken_again_before_the_diff_keeps_the_new_name() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    retake_old_name(&f)();
    let moved = row(&baseline, "moved.txt");
    assert_eq!(moved.status, FileStatus::Added);
    assert!(moved.kept_on_revert);
    let refused = revert_row(&baseline, "moved.txt", &["moved.txt"], || {});
    assert!(
        matches!(refused, Err(ChangesError::Refused(_))),
        "{refused:?}"
    );
    assert_eq!(f.text("moved.txt").as_deref(), Some("kept in git\n"));
    assert_eq!(
        f.text("notes.txt").as_deref(),
        Some("somebody else's notes\n")
    );
    // Revert all skips the kept new name and writes only the changed file the review shows.
    let done = revert_all(&baseline, &[], || {});
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(f.text("moved.txt").as_deref(), Some("kept in git\n"));
}

/// After the diff the row is a rename; the old name is taken in the window before the first write. The
/// refusal of aliases (the name a restore would create must be free) stops it before anything is written.
#[test]
fn an_old_name_taken_again_after_the_diff_is_not_written_over_by_revert_on_the_row() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    let hook = retake_old_name(&f);
    let result = revert_row(&baseline, "moved.txt", &["moved.txt"], hook);
    assert!(
        matches!(result, Err(ChangesError::Refused(_))),
        "{result:?}"
    );
    assert_eq!(f.text("moved.txt").as_deref(), Some("kept in git\n"));
    assert_eq!(
        f.text("notes.txt").as_deref(),
        Some("somebody else's notes\n")
    );
}

#[test]
fn an_old_name_taken_again_after_the_diff_is_not_written_over_by_revert_all() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    f.mv("notes.txt", "moved.txt");
    let hook = retake_old_name(&f);
    let result = revert_all(&baseline, &["moved.txt"], hook);
    assert!(
        matches!(result, Err(ChangesError::Refused(_))),
        "{result:?}"
    );
    assert_eq!(f.text("moved.txt").as_deref(), Some("kept in git\n"));
    assert_eq!(
        f.text("notes.txt").as_deref(),
        Some("somebody else's notes\n")
    );
}

/// A file the chat just wrote (not kept): 9 MiB of binary data whose last byte changes after the diff, with
/// the same length and modified time. Past the old 8 MiB re-read limit; the delete must not happen.
fn a_new_large_binary(f: &Fixture) -> PathBuf {
    let path = f.repo.join("New.bin");
    let mut bytes = vec![0_u8; 9 << 20];
    *bytes.last_mut().unwrap() = 1;
    std::fs::write(&path, bytes).unwrap();
    path
}

fn flipped_large_binary(f: &Fixture) {
    let bytes = std::fs::read(f.repo.join("New.bin")).unwrap();
    assert_eq!(bytes.len(), 9 << 20);
    assert_eq!(bytes.last(), Some(&2));
}

#[test]
fn a_new_large_binary_file_that_changed_after_the_diff_is_not_deleted_by_revert_on_the_row() {
    let (f, baseline) = Fixture::new(&[("a", b"a\n")], &[]);
    let hook = flip_last_byte(a_new_large_binary(&f));
    let added = row(&baseline, "New.bin");
    assert_eq!(added.status, FileStatus::Added);
    assert_eq!(added.content, ContentKind::Binary);
    assert!(!added.kept_on_revert);
    let result = revert_row(&baseline, "New.bin", &["New.bin"], hook);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    flipped_large_binary(&f);
}

#[test]
fn a_new_large_binary_file_that_changed_after_the_diff_is_not_deleted_by_revert_all() {
    let (f, baseline) = Fixture::new(&[("a", b"a\n")], &[]);
    let hook = flip_last_byte(a_new_large_binary(&f));
    let result = revert_all(&baseline, &["New.bin"], hook);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    flipped_large_binary(&f);
}

#[test]
fn a_too_large_edit_that_keeps_length_and_mtime_is_not_overwritten() {
    let base = vec![b'a'; 5 << 20];
    let (f, baseline) = Fixture::new(&[("big.txt", &base)], &[]);
    let mut shown = base;
    *shown.last_mut().unwrap() = b'b';
    std::fs::write(f.repo.join("big.txt"), &shown).unwrap();
    assert_eq!(row(&baseline, "big.txt").content, ContentKind::TooLarge);
    let hook = flip_last_byte(f.repo.join("big.txt"));
    let result = revert_row(&baseline, "big.txt", &[], hook);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(
        *std::fs::read(f.repo.join("big.txt"))
            .unwrap()
            .last()
            .unwrap(),
        2
    );
}

#[test]
fn a_too_large_new_file_that_changes_is_not_deleted() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    let path = f.repo.join("new.txt");
    std::fs::write(&path, vec![b'a'; 5 << 20]).unwrap();
    assert_eq!(row(&baseline, "new.txt").content, ContentKind::TooLarge);
    let result = revert_row(
        &baseline,
        "new.txt",
        &["new.txt"],
        flip_last_byte(path.clone()),
    );
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(*std::fs::read(path).unwrap().last().unwrap(), 2);
}

#[test]
fn an_unchanged_too_large_edit_can_be_reverted() {
    let base = vec![b'a'; 5 << 20];
    let (f, baseline) = Fixture::new(&[("big.txt", &base)], &[]);
    let mut shown = base.clone();
    *shown.last_mut().unwrap() = b'b';
    std::fs::write(f.repo.join("big.txt"), shown).unwrap();
    assert_eq!(row(&baseline, "big.txt").content, ContentKind::TooLarge);
    let result = revert_row(&baseline, "big.txt", &[], || {});
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read(f.repo.join("big.txt")).unwrap(), base);
}

fn git_bytes(repo: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    output.stdout
}

#[test]
fn a_new_file_added_to_git_during_revert_is_kept() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    std::fs::write(f.repo.join("new.txt"), b"new content\n").unwrap();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    for target_all in [false, true] {
        let result = if target_all {
            revert_all(&baseline, &["new.txt"], || {
                git(&f.repo, &["add", "new.txt"]);
            })
        } else {
            revert_row(&baseline, "new.txt", &["new.txt"], || {
                git(&f.repo, &["add", "new.txt"]);
            })
        };
        assert!(
            result.is_err(),
            "newly tracked file must be kept (all={target_all}): {result:?}"
        );
        assert_eq!(
            std::fs::read(f.repo.join("new.txt")).unwrap(),
            b"new content\n"
        );
        assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);
        let indexed = git_bytes(&f.repo, &["show", ":new.txt"]);
        assert_eq!(indexed, b"new content\n");
        assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
        git(&f.repo, &["reset", "-q", "HEAD", "--", "new.txt"]);
    }
}

#[test]
fn a_new_file_ignored_during_revert_is_kept() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    std::fs::write(f.repo.join("new.txt"), b"new content\n").unwrap();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let result = revert_row(&baseline, "new.txt", &["new.txt"], || {
        std::fs::write(f.repo.join(".gitignore"), b"new.txt\n").unwrap();
    });
    assert!(
        result.is_err(),
        "newly ignored file must be kept: {result:?}"
    );
    assert_eq!(
        std::fs::read(f.repo.join("new.txt")).unwrap(),
        b"new content\n"
    );
    assert_eq!(
        std::fs::read(f.repo.join(".gitignore")).unwrap(),
        b"new.txt\n"
    );
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
    assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);

    // Control: removing the ignore rule lets ordinary chat-created Revert delete new.txt.
    std::fs::remove_file(f.repo.join(".gitignore")).unwrap();
    let ok = revert_row(&baseline, "new.txt", &["new.txt"], || {});
    assert!(ok.is_ok(), "ordinary new file can be reverted: {ok:?}");
    assert!(!f.repo.join("new.txt").exists());
    assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn indistinguishable_file_identifiers_refuse_with_an_accurate_reason() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    let link = f.repo.join("new.txt");
    std::fs::hard_link(f.repo.join("tracked"), &link).unwrap();
    // A hard link inherits the original file's modified time. Make the row eligible
    // for deletion so this test reaches the separate alias check.
    set_time(&link, SystemTime::now());
    assert!(!row(&baseline, "new.txt").kept_on_revert);
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let result = revert_row(&baseline, "new.txt", &["new.txt"], || {});
    assert_eq!(
        result.unwrap_err().to_string(),
        "Revert could not tell whether these paths refer to the same file. The files were kept. Check their names and try again."
    );
    assert_eq!(std::fs::read(f.repo.join("new.txt")).unwrap(), NOTES);
    assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn non_unique_inode_identifiers_refuse_deleting_revert_but_keep_edits_revertable() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    std::fs::write(f.repo.join("new.txt"), b"new content\n").unwrap();
    std::fs::write(f.repo.join("tracked"), b"edited\n").unwrap();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let fresh = crate::refresh(&baseline).unwrap();
    let file = fresh.file("new.txt").unwrap();
    let root =
        crate::files::CheckedRoot::open(&baseline.repo().root, baseline.root_identity()).unwrap();
    crate::files::NON_UNIQUE_IDENTITIES.with(|flag| flag.set(true));
    let row_err = super::refuse_aliases(&baseline, &root, &fresh, &[file], false);
    let edit_ok = super::refuse_aliases(
        &baseline,
        &root,
        &fresh,
        &[fresh.file("tracked").unwrap()],
        false,
    );
    crate::files::NON_UNIQUE_IDENTITIES.with(|flag| flag.set(false));
    assert_eq!(
        row_err.unwrap_err().to_string(),
        "Revert could not tell whether these paths refer to the same file. The files were kept. Check their names and try again."
    );
    assert!(edit_ok.is_ok(), "{edit_ok:?}");
    assert_eq!(
        std::fs::read(f.repo.join("new.txt")).unwrap(),
        b"new content\n"
    );
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn case_twin_cache_lists_parent_folder_once_across_multiple_targets() {
    let (_f, baseline) = Fixture::new(&[("sub/a.txt", b"a\n"), ("sub/b.txt", b"b\n")], &[]);
    let root =
        crate::files::CheckedRoot::open(&baseline.repo().root, baseline.root_identity()).unwrap();
    let mut cache = crate::files::CaseTwinCache::default();
    assert!(cache.has_case_twin(&root, b"sub/A.txt").unwrap());
    assert!(cache.has_case_twin(&root, b"sub/B.txt").unwrap());
    assert!(!cache.has_case_twin(&root, b"sub/c.txt").unwrap());
    assert_eq!(cache.dir_reads, 1);
}
