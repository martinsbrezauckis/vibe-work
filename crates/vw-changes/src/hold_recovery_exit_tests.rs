//! Recorded-state controls for Revert recovery and its journal disposition.

use std::path::{Path, PathBuf};

use std::sync::atomic::Ordering;

use crate::SessionDir;
use crate::hold_recovery::{HoldRecord, HoldState, recover_notes};

const HOLD: &str = ".vw-revert-hold-314-1.tmp";
const ORIGINAL: &str = "original";
const TEMP: &str = ".vw-revert-314-2.tmp";
const PREVIOUS: &[u8] = b"previous bytes";
const OTHER: &[u8] = b"independent bytes";

struct Fixture {
    scratch: PathBuf,
    repo: PathBuf,
    session: SessionDir,
    record: HoldRecord,
}

impl Fixture {
    fn new() -> Self {
        let scratch = std::env::temp_dir().join(format!(
            "vw-hold-exits-{}-{}",
            std::process::id(),
            super::NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = scratch.join("repo");
        let data = scratch.join("data");
        std::fs::create_dir_all(&repo).unwrap();
        let repo = repo.canonicalize().unwrap();
        crate::prepare_root(&data).unwrap();
        let session = SessionDir::open(&data, "s1").unwrap();
        std::fs::create_dir(session.holds_dir()).unwrap();
        std::fs::write(repo.join(HOLD), PREVIOUS).unwrap();
        let record = HoldRecord {
            version: 1,
            id: "fixture".into(),
            repo_root: repo.clone(),
            root_identity: identity(&repo),
            rel_path: ORIGINAL.as_bytes().into(),
            hold_rel_path: HOLD.as_bytes().into(),
            hold_name: HOLD.into(),
            temp_name: None,
            temp_identity: None,
            expected_identity: Some(identity(&repo.join(HOLD))),
            held_identity: None,
            held_is_symlink: false,
            held_len: Some(PREVIOUS.len() as u64),
            state: HoldState::Active,
        };
        Self {
            scratch,
            repo,
            session,
            record,
        }
    }

    fn journal(&self) -> PathBuf {
        self.session.holds_dir().join("fixture.json")
    }

    fn save(&self) {
        std::fs::write(self.journal(), serde_json::to_vec(&self.record).unwrap()).unwrap();
    }

    fn recover(&self) -> Vec<String> {
        recover_notes(&self.repo, identity(&self.repo), &self.session)
    }

    fn assert_mismatch(&self) {
        assert_eq!(
            self.recover(),
            vec![format!(
                "Revert found a different item at {HOLD} while looking for the previous copy of {ORIGINAL}. The item was kept."
            )]
        );
        assert!(self.journal().is_file());
    }

    fn assert_kept(&self, original: &str, hold: &str) {
        assert_eq!(
            self.recover(),
            vec![format!(
                "Revert could not verify the previous copy of {original} at {hold}. Vibe Work left that file as it is. Check it before you remove it."
            )]
        );
        assert!(self.journal().is_file());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.scratch);
    }
}

fn identity(path: &Path) -> (u64, u64) {
    let file = if path.is_dir() {
        cap_std::fs::Dir::open_ambient_dir(path, cap_std::ambient_authority())
            .unwrap()
            .into_std_file()
    } else {
        std::fs::File::open(path).unwrap()
    };
    vw_platform::final_path::identity(&file)
        .unwrap()
        .0
        .components()
}

#[test]
fn matching_hold_and_free_original_restore_and_resolve() {
    let f = Fixture::new();
    f.save();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(HOLD).exists());
    assert!(!f.journal().exists());
}

#[test]
fn matching_hold_and_occupied_original_keep_both() {
    let f = Fixture::new();
    f.save();
    std::fs::write(f.repo.join(ORIGINAL), OTHER).unwrap();
    assert_eq!(
        f.recover(),
        vec![format!(
            "{HOLD} holds a previous copy of {ORIGINAL} from an interrupted Revert because {ORIGINAL} already exists. Both were kept."
        )]
    );
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), OTHER);
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert!(f.journal().is_file());
}

#[test]
fn legacy_conflict_retries_after_original_is_free() {
    let mut f = Fixture::new();
    f.record.state = HoldState::KeptConflict;
    f.save();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), PREVIOUS);
    assert!(!f.journal().exists());
}

#[test]
fn type_mismatch_preserves_entry_record_and_notice() {
    let f = Fixture::new();
    f.save();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    std::fs::create_dir(f.repo.join(HOLD)).unwrap();
    std::fs::write(f.repo.join(HOLD).join("contents"), OTHER).unwrap();
    f.assert_mismatch();
    assert_eq!(
        std::fs::read(f.repo.join(HOLD).join("contents")).unwrap(),
        OTHER
    );
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn identity_mismatch_preserves_entry_record_and_notice() {
    let f = Fixture::new();
    f.save();
    std::fs::write(f.repo.join("other-fixture"), OTHER).unwrap();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    std::fs::rename(f.repo.join("other-fixture"), f.repo.join(HOLD)).unwrap();
    f.assert_mismatch();
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), OTHER);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn legacy_held_identity_cannot_override_the_original_identity() {
    let mut f = Fixture::new();
    std::fs::write(f.repo.join("other-fixture"), OTHER).unwrap();
    f.record.held_identity = Some(identity(&f.repo.join("other-fixture")));
    f.save();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    std::fs::rename(f.repo.join("other-fixture"), f.repo.join(HOLD)).unwrap();
    f.assert_mismatch();
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), OTHER);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn missing_hold_and_verified_original_resolve() {
    let f = Fixture::new();
    f.save();
    std::fs::rename(f.repo.join(HOLD), f.repo.join(ORIGINAL)).unwrap();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), PREVIOUS);
    assert!(!f.journal().exists());
}

#[test]
fn missing_hold_and_verified_replacement_resolve() {
    let mut f = Fixture::new();
    std::fs::write(f.repo.join(TEMP), OTHER).unwrap();
    f.record.temp_name = Some(TEMP.into());
    f.record.temp_identity = Some(identity(&f.repo.join(TEMP)));
    f.save();
    std::fs::rename(f.repo.join(TEMP), f.repo.join(ORIGINAL)).unwrap();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), OTHER);
    assert!(!f.journal().exists());
}

#[test]
fn missing_hold_and_missing_original_keep_recovery_information() {
    let f = Fixture::new();
    f.save();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    f.assert_kept(ORIGINAL, HOLD);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn missing_hold_and_unrelated_original_keep_recovery_information() {
    let f = Fixture::new();
    f.save();
    std::fs::write(f.repo.join(ORIGINAL), OTHER).unwrap();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    f.assert_kept(ORIGINAL, HOLD);
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), OTHER);
}

#[test]
fn unavailable_parent_keeps_and_reports_recorded_location() {
    let mut f = Fixture::new();
    f.record.rel_path = b"sub/original".to_vec();
    f.record.hold_rel_path = format!("sub/{HOLD}").into_bytes();
    f.save();
    f.assert_kept("sub/original", &format!("sub/{HOLD}"));
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn unreadable_journal_reports_its_path_and_keeps_entries() {
    let f = Fixture::new();
    std::fs::create_dir(f.journal()).unwrap();
    assert_eq!(
        f.recover(),
        vec![format!(
            "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
            f.journal().display()
        )]
    );
    assert!(f.journal().is_dir());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn corrupt_journal_reports_its_path_and_keeps_entries() {
    let f = Fixture::new();
    std::fs::write(f.journal(), b"{").unwrap();
    assert_eq!(
        f.recover(),
        vec![format!(
            "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
            f.journal().display()
        )]
    );
    assert_eq!(std::fs::read(f.journal()).unwrap(), b"{");
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(ORIGINAL).exists());
}

#[test]
fn invalid_hold_name_keeps_journal_and_never_uses_name() {
    let mut f = Fixture::new();
    f.record.hold_name = "unrelated".into();
    f.save();
    assert_eq!(
        f.recover(),
        vec![format!(
            "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
            f.journal().display()
        )]
    );
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn matching_original_and_duplicate_hold_resolve() {
    let f = Fixture::new();
    f.save();
    std::fs::hard_link(f.repo.join(HOLD), f.repo.join(ORIGINAL)).unwrap();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), PREVIOUS);
    assert!(!f.repo.join(HOLD).exists());
    assert!(!f.journal().exists());
}

#[test]
fn unknown_hold_identity_keeps_record_and_entry() {
    let mut f = Fixture::new();
    f.record.expected_identity = None;
    f.save();
    f.assert_kept(ORIGINAL, HOLD);
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn changed_root_identity_keeps_record_and_entry() {
    let mut f = Fixture::new();
    f.record.root_identity.1 ^= 1;
    f.save();
    f.assert_kept(ORIGINAL, HOLD);
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn foreign_workspace_record_is_ignored() {
    let mut f = Fixture::new();
    f.record.repo_root = f.scratch.join("other-repo");
    f.save();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn unsupported_record_version_reports_journal() {
    let mut f = Fixture::new();
    f.record.version += 1;
    f.save();
    assert_eq!(
        f.recover(),
        vec![format!(
            "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
            f.journal().display()
        )]
    );
    assert!(f.journal().is_file());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn invalid_journal_directory_reports_location() {
    let f = Fixture::new();
    let dir = f.session.holds_dir();
    std::fs::remove_dir(&dir).unwrap();
    std::fs::write(&dir, b"still here").unwrap();
    assert_eq!(
        f.recover(),
        vec![format!(
            "Revert could not read its recovery information at {}. A previous copy of a file may still be kept in that folder.",
            dir.display()
        )]
    );
    assert_eq!(std::fs::read(dir).unwrap(), b"still here");
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn independent_review_does_not_consume_a_live_journal() {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    let f = Fixture::new();
    let original = f.repo.join(ORIGINAL);
    std::fs::rename(f.repo.join(HOLD), &original).unwrap();
    let journal = crate::hold_recovery::JournalGuard::begin(
        &f.session,
        &f.repo,
        f.record.root_identity,
        ORIGINAL.as_bytes(),
        HOLD,
        None,
        f.record.expected_identity,
        false,
        f.record.held_len,
    )
    .unwrap();
    let (begin_tx, begin_rx) = channel();
    let (done_tx, done_rx) = channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            begin_tx.send(()).unwrap();
            done_tx.send(f.recover()).unwrap();
        });
        begin_rx.recv().unwrap();
        let during_move = done_rx.recv_timeout(Duration::from_millis(200));
        // Release the normal operation before asserting, so a failed assertion cannot deadlock the fixture.
        let _finished = journal.finish();
        assert_eq!(during_move, Err(RecvTimeoutError::Timeout));
        assert_eq!(done_rx.recv().unwrap(), Vec::<String>::new());
    });
    assert_eq!(std::fs::read(original).unwrap(), PREVIOUS);
    assert_eq!(std::fs::read_dir(f.session.holds_dir()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn legacy_same_length_symlink_without_identity_is_not_restored() {
    let mut f = Fixture::new();
    f.record.expected_identity = None;
    f.record.held_is_symlink = true;
    f.record.held_len = Some(6);
    f.save();
    std::fs::remove_file(f.repo.join(HOLD)).unwrap();
    std::os::unix::fs::symlink("target", f.repo.join(HOLD)).unwrap();
    f.assert_kept(ORIGINAL, HOLD);
    assert_eq!(
        std::fs::read_link(f.repo.join(HOLD)).unwrap(),
        Path::new("target")
    );
    assert!(std::fs::symlink_metadata(f.repo.join(ORIGINAL)).is_err());
}

#[test]
fn no_journal_directory_or_records_is_quiet() {
    let f = Fixture::new();
    assert_eq!(f.recover(), Vec::<String>::new());
    std::fs::remove_dir(f.session.holds_dir()).unwrap();
    assert_eq!(f.recover(), Vec::<String>::new());
    assert_eq!(std::fs::read(f.repo.join(HOLD)).unwrap(), PREVIOUS);
}

#[test]
fn recovery_never_removes_a_recorded_temporary_entry() {
    // Recovery restores the previous copy and resolves the record, but it never unlinks the temporary entry:
    // whether its identity matches the record or not, it stays where it is.
    for own_temp in [true, false] {
        let mut f = Fixture::new();
        std::fs::write(f.repo.join(TEMP), OTHER).unwrap();
        f.record.temp_name = Some(TEMP.into());
        let (dev, ino) = identity(&f.repo.join(TEMP));
        f.record.temp_identity = Some((dev, if own_temp { ino } else { ino ^ 1 }));
        f.save();
        assert_eq!(f.recover(), Vec::<String>::new());
        assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), PREVIOUS);
        assert!(!f.journal().exists());
        assert_eq!(std::fs::read(f.repo.join(TEMP)).unwrap(), OTHER);
    }
}

#[test]
fn recovery_keeps_a_recorded_temporary_entry_that_was_edited_or_gained_a_hard_link() {
    for edit in [true, false] {
        let mut f = Fixture::new();
        std::fs::write(f.repo.join(TEMP), OTHER).unwrap();
        f.record.temp_name = Some(TEMP.into());
        f.record.temp_identity = Some(identity(&f.repo.join(TEMP)));
        f.save();
        // After the interruption, a person edits the very file the record names, or links to it.
        if edit {
            std::fs::write(f.repo.join(TEMP), b"the person's edit").unwrap();
        } else {
            std::fs::hard_link(f.repo.join(TEMP), f.repo.join("second-name")).unwrap();
        }
        assert_eq!(f.recover(), Vec::<String>::new());
        assert_eq!(std::fs::read(f.repo.join(ORIGINAL)).unwrap(), PREVIOUS);
        assert!(!f.journal().exists());
        let kept = std::fs::read(f.repo.join(TEMP))
            .unwrap_or_else(|e| panic!("a recorded temporary entry was removed: {e}"));
        assert_eq!(
            kept,
            if edit {
                b"the person's edit".to_vec()
            } else {
                OTHER.to_vec()
            }
        );
    }
}

include!("hold_recovery_exit_more_tests.rs");
