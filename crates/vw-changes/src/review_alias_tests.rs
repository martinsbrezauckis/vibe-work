//! A renamed and edited file can appear as separate added and deleted rows.
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Target, revert_with_case};
use crate::not_run::not_run;
use crate::{Baseline, SessionDir};

/// These scenarios need two names that differ only in case to be two files (a case-sensitive file system);
/// on a case-insensitive one `review_case_tests` covers the same ground.
fn names_are_case_sensitive() -> bool {
    let id = format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let upper = std::env::temp_dir().join(format!("vw-probe-{id}-A"));
    let _ = std::fs::write(&upper, "");
    let same = std::env::temp_dir()
        .join(format!("vw-probe-{id}-a"))
        .exists();
    let _ = std::fs::remove_file(&upper);
    !same
}

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> (Self, Baseline) {
        let root = std::env::temp_dir().join(format!(
            "vw-alias-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "Example"],
            &["config", "user.email", "example@example.test"],
        ] {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(repo.join("Readme"), "before\n").unwrap();
        for args in [&["add", "Readme"][..], &["commit", "-qm", "Start"]] {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let data = root.join("data");
        crate::prepare_root(&data).unwrap();
        let baseline = Baseline::take(
            crate::discover(&repo).unwrap().unwrap(),
            SessionDir::open(&data, "s").unwrap(),
        )
        .unwrap();
        std::fs::rename(repo.join("Readme"), repo.join("README")).unwrap();
        std::fs::write(repo.join("README"), "changed\n").unwrap();
        (Self(root), baseline)
    }
    fn content(&self) -> Option<Vec<u8>> {
        std::fs::read(self.0.join("repo/README")).ok()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ambiguous_case_alias_is_refused_for_one_file() {
    if !names_are_case_sensitive() {
        not_run!(
            "needs a case-sensitive file system: names that differ only in case are one file on this one"
        );
        return;
    }
    let (f, baseline) = Fixture::new();
    let diff = crate::refresh(&baseline).unwrap();
    let added = diff.file("README").unwrap();
    let result = revert_with_case(
        &baseline,
        &Target::File {
            path: added.path.clone(),
            blob: added.blob.clone(),
        },
        &["README".into()],
        true,
    );
    assert!(
        result.is_err(),
        "the new spelling aliases a file from the baseline"
    );
    assert_eq!(f.content().as_deref(), Some(b"changed\n".as_slice()));
}

#[test]
fn ambiguous_case_alias_is_refused_before_revert_all_writes() {
    if !names_are_case_sensitive() {
        not_run!(
            "needs a case-sensitive file system: names that differ only in case are one file on this one"
        );
        return;
    }
    let (f, baseline) = Fixture::new();
    let diff = crate::refresh(&baseline).unwrap();
    let result = revert_with_case(
        &baseline,
        &Target::All {
            fingerprint: diff.fingerprint,
        },
        &["README".into()],
        true,
    );
    assert!(result.is_err(), "restore and delete refer to the same file");
    assert_eq!(f.content().as_deref(), Some(b"changed\n".as_slice()));
    assert!(!f.0.join("repo/Readme").exists());
}

#[test]
fn shared_file_identity_is_refused_even_on_case_sensitive_filesystems() {
    if !names_are_case_sensitive() {
        not_run!(
            "needs a case-sensitive file system: names that differ only in case are one file on this one"
        );
        return;
    }
    let (f, baseline) = Fixture::new();
    std::fs::hard_link(f.0.join("repo/README"), f.0.join("repo/Readme")).unwrap();
    let diff = crate::refresh(&baseline).unwrap();
    let added = diff.file("README").unwrap();
    let result = revert_with_case(
        &baseline,
        &Target::File {
            path: added.path.clone(),
            blob: added.blob.clone(),
        },
        &["README".into()],
        false,
    );
    assert!(
        result.is_err(),
        "a baseline path and the deletion are the same file"
    );
    assert_eq!(f.content().as_deref(), Some(b"changed\n".as_slice()));
}

#[test]
fn distinct_case_sensitive_paths_can_be_reverted() {
    if !names_are_case_sensitive() {
        not_run!(
            "needs a case-sensitive file system: names that differ only in case are one file on this one"
        );
        return;
    }
    let (f, baseline) = Fixture::new();
    let diff = crate::refresh(&baseline).unwrap();
    let result = revert_with_case(
        &baseline,
        &Target::All {
            fingerprint: diff.fingerprint,
        },
        &["README".into()],
        false,
    );
    assert!(result.is_ok());
    assert!(f.content().is_none());
    assert_eq!(std::fs::read(f.0.join("repo/Readme")).unwrap(), b"before\n");
}

#[test]
fn a_new_name_sharing_an_unchanged_baseline_file_is_not_deleted() {
    if !names_are_case_sensitive() {
        not_run!(
            "needs a case-sensitive file system: names that differ only in case are one file on this one"
        );
        return;
    }
    let (f, baseline) = Fixture::new();
    let repo = f.0.join("repo");
    std::fs::remove_file(repo.join("README")).unwrap();
    std::fs::write(repo.join("Readme"), "before\n").unwrap();
    std::fs::hard_link(repo.join("Readme"), repo.join("README")).unwrap();
    let diff = crate::refresh(&baseline).unwrap();
    assert!(diff.file("Readme").is_none());
    let added = diff.file("README").unwrap();
    let result = revert_with_case(
        &baseline,
        &Target::File {
            path: added.path.clone(),
            blob: added.blob.clone(),
        },
        &["README".into()],
        false,
    );
    assert!(result.is_err(), "{result:?}");
    assert!(repo.join("README").exists());
}
