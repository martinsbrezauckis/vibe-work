#![allow(clippy::unwrap_used)]

use std::fs;
use std::io;

use super::*;
use crate::{Change, Request};

#[cfg(unix)]
fn swap_after_final_verify(root: &std::path::Path) {
    let target = root.join("target");
    fs::rename(&target, root.join("reviewed-old")).unwrap();
    fs::write(target, b"newcomer").unwrap();
}

#[cfg(unix)]
#[test]
fn edit_refuses_a_leaf_swapped_after_final_verification() {
    let root = resolved_tempdir();
    fs::write(root.path().join("target"), b"reviewed").unwrap();
    let proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-edit".into(),
            reason: "Edit reviewed file".into(),
            changes: vec![Change::Edit {
                path: "target".into(),
                content: b"approved".to_vec(),
            }],
        },
    )
    .unwrap();
    let path = root.path().to_path_buf();
    AFTER_LEAF_VERIFY
        .with(|slot| *slot.borrow_mut() = Some(Box::new(move || swap_after_final_verify(&path))));
    let result = proposal.apply(Decision::Approve);
    assert!(
        result.is_err(),
        "late leaf replacement must refuse the edit"
    );
    assert_eq!(fs::read(root.path().join("target")).unwrap(), b"newcomer");
    assert_eq!(
        fs::read(root.path().join("reviewed-old")).unwrap(),
        b"reviewed"
    );
}

#[cfg(unix)]
#[test]
fn remove_refuses_a_leaf_swapped_after_final_verification() {
    let root = resolved_tempdir();
    fs::write(root.path().join("target"), b"reviewed").unwrap();
    let proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-remove".into(),
            reason: "Remove reviewed file".into(),
            changes: vec![Change::Remove {
                path: "target".into(),
            }],
        },
    )
    .unwrap();
    let path = root.path().to_path_buf();
    AFTER_LEAF_VERIFY
        .with(|slot| *slot.borrow_mut() = Some(Box::new(move || swap_after_final_verify(&path))));
    let result = proposal.apply(Decision::Approve);
    assert!(
        result.is_err(),
        "late leaf replacement must refuse the remove"
    );
    assert_eq!(fs::read(root.path().join("target")).unwrap(), b"newcomer");
    assert_eq!(
        fs::read(root.path().join("reviewed-old")).unwrap(),
        b"reviewed"
    );
}

#[cfg(unix)]
fn newcomer_after_hold(change: Change) {
    let root = resolved_tempdir();
    fs::write(root.path().join("target"), b"reviewed").unwrap();
    let proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-late-newcomer".into(),
            reason: "Apply reviewed change".into(),
            changes: vec![change],
        },
    )
    .unwrap();
    let path = root.path().join("target");
    AFTER_HOLD.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || fs::write(path, b"newcomer").unwrap()));
    });
    let failure = proposal.apply(Decision::Approve).unwrap_err();
    let Error::StaleHeld { path, held_at } = &failure.error else {
        panic!("expected a held stale result: {:?}", failure.error);
    };
    assert_eq!(path, Path::new("target"));
    assert_eq!(failure.record.decision, Status::Stale);
    assert_eq!(fs::read(root.path().join("target")).unwrap(), b"newcomer");
    assert_eq!(fs::read(root.path().join(held_at)).unwrap(), b"reviewed");
    assert_eq!(
        failure.record.problem.as_ref().unwrap().message,
        format!(
            "This file changed before the approved change could finish. The earlier file is kept at {}.",
            held_at.display()
        )
    );
}

#[cfg(unix)]
#[test]
fn edit_keeps_verified_original_when_newcomer_appears_after_hold() {
    newcomer_after_hold(Change::Edit {
        path: "target".into(),
        content: b"approved".to_vec(),
    });
}

#[cfg(unix)]
#[test]
fn remove_keeps_verified_original_when_newcomer_appears_after_hold() {
    newcomer_after_hold(Change::Remove {
        path: "target".into(),
    });
}

#[test]
fn write_error_reports_the_exact_applied_prefix_and_stops() {
    // Proposals refuse a folder reached through a symbolic link, and the macOS temporary folder lies below
    // the `/var` link, so the fixture lives below the resolved temporary folder.
    let base = std::env::temp_dir();
    let base = if cfg!(unix) {
        base.canonicalize().unwrap()
    } else {
        base
    };
    let root = tempfile::tempdir_in(base).unwrap();
    let proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-1".into(),
            reason: "Add three profiles".into(),
            changes: ["first", "fails", "last"]
                .into_iter()
                .map(|path| Change::Add {
                    path: path.into(),
                    content: b"profile".to_vec(),
                })
                .collect(),
        },
    )
    .unwrap();
    let mut calls = Vec::new();
    let failure = run_with(&proposal, Decision::Approve, |context, file, plan| {
        calls.push(file.path.clone());
        if file.path == std::path::Path::new("fails") {
            return Err(Error::io(
                &file.path,
                io::Error::other("injected write failure"),
            ));
        }
        write(context, file, plan)
    })
    .unwrap_err();
    assert_eq!(
        calls,
        vec![std::path::PathBuf::from("first"), "fails".into()]
    );
    assert_eq!(failure.record.decision, Status::Failed);
    assert_eq!(
        failure.record.applied,
        vec![std::path::PathBuf::from("first")]
    );
    assert_eq!(
        failure.record.problem.as_ref().unwrap().path.as_deref(),
        Some(std::path::Path::new("fails"))
    );
    assert_eq!(fs::read(root.path().join("first")).unwrap(), b"profile");
    assert!(!root.path().join("fails").exists());
    assert!(!root.path().join("last").exists());
    let json = serde_json::to_string(&failure.record).unwrap();
    let restored: Record = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, *failure.record);
}

#[cfg(unix)]
fn resolved_tempdir() -> tempfile::TempDir {
    let base = std::env::temp_dir().canonicalize().unwrap();
    tempfile::tempdir_in(base).unwrap()
}

#[cfg(unix)]
fn swap_parent_to_symlink(root: &std::path::Path, child: &str, outside: &std::path::Path) {
    fs::rename(root.join(child), root.join(format!("{child}-moved"))).unwrap();
    std::os::unix::fs::symlink(outside, root.join(child)).unwrap();
}

#[cfg(unix)]
#[test]
fn swapped_parent_directory_cannot_redirect_edit() {
    let root = resolved_tempdir();
    let outside = resolved_tempdir();
    fs::create_dir(root.path().join("dir")).unwrap();
    fs::write(root.path().join("dir/target"), b"inside").unwrap();
    fs::write(outside.path().join("target"), b"outside").unwrap();
    let proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-1".into(),
            reason: "Edit after trigger".into(),
            changes: vec![
                Change::Add {
                    path: "trigger".into(),
                    content: b"ok".to_vec(),
                },
                Change::Edit {
                    path: "dir/target".into(),
                    content: b"hijacked".to_vec(),
                },
            ],
        },
    )
    .unwrap();
    let result = run_with(&proposal, Decision::Approve, |context, file, plan| {
        let outcome = write(context, file, plan);
        if file.path == std::path::Path::new("trigger") {
            swap_parent_to_symlink(root.path(), "dir", outside.path());
        }
        outcome
    });
    assert!(result.is_err(), "swapped parent must abort edit");
    assert_eq!(fs::read(outside.path().join("target")).unwrap(), b"outside");
}

#[cfg(unix)]
#[test]
fn swapped_parent_directory_cannot_redirect_remove() {
    let root = resolved_tempdir();
    let outside = resolved_tempdir();
    fs::create_dir(root.path().join("dir")).unwrap();
    fs::write(root.path().join("dir/target"), b"inside").unwrap();
    fs::write(outside.path().join("target"), b"outside").unwrap();
    let proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-1".into(),
            reason: "Remove after trigger".into(),
            changes: vec![
                Change::Add {
                    path: "trigger".into(),
                    content: b"ok".to_vec(),
                },
                Change::Remove {
                    path: "dir/target".into(),
                },
            ],
        },
    )
    .unwrap();
    let result = run_with(&proposal, Decision::Approve, |context, file, plan| {
        let outcome = write(context, file, plan);
        if file.path == std::path::Path::new("trigger") {
            swap_parent_to_symlink(root.path(), "dir", outside.path());
        }
        outcome
    });
    assert!(result.is_err(), "swapped parent must abort remove");
    assert_eq!(fs::read(outside.path().join("target")).unwrap(), b"outside");
}

#[cfg(unix)]
#[test]
fn swapped_parent_directory_cannot_redirect_new_directory_add() {
    let root = resolved_tempdir();
    let outside = resolved_tempdir();
    fs::create_dir(root.path().join("dir")).unwrap();
    let proposal = Proposal::with_new_directories(
        root.path(),
        Request {
            session_id: "session-1".into(),
            reason: "Add under new subdir after trigger".into(),
            changes: vec![
                Change::Add {
                    path: "trigger".into(),
                    content: b"ok".to_vec(),
                },
                Change::Add {
                    path: "dir/sub/created".into(),
                    content: b"hijacked".to_vec(),
                },
            ],
        },
    )
    .unwrap();
    let result = run_with(&proposal, Decision::Approve, |context, file, plan| {
        let outcome = write(context, file, plan);
        if file.path == std::path::Path::new("trigger") {
            swap_parent_to_symlink(root.path(), "dir", outside.path());
        }
        outcome
    });
    assert!(
        result.is_err(),
        "swapped parent must abort create_parents add"
    );
    assert!(!outside.path().join("sub").exists());
}

#[cfg(unix)]
#[test]
fn a_parent_missing_at_preflight_must_be_created_by_this_batch() {
    let root = resolved_tempdir();
    let proposal = Proposal::with_new_directories(
        root.path(),
        Request {
            session_id: "session-1".into(),
            reason: "Create a file in a new directory".into(),
            changes: vec![
                Change::Add {
                    path: "trigger".into(),
                    content: b"ok".to_vec(),
                },
                Change::Add {
                    path: "new/target".into(),
                    content: b"proposed".to_vec(),
                },
            ],
        },
    )
    .unwrap();
    let result = run_with(&proposal, Decision::Approve, |context, file, plan| {
        let outcome = write(context, file, plan);
        if file.path == Path::new("trigger") {
            fs::create_dir(root.path().join("new")).unwrap();
        }
        outcome
    });
    assert!(result.is_err(), "the batch must refuse an unplanned parent");
    assert!(!root.path().join("new/target").exists());
}

#[cfg(unix)]
#[test]
fn replaced_parent_directory_with_another_dir_cannot_redirect_edit() {
    let root = resolved_tempdir();
    fs::create_dir(root.path().join("dir")).unwrap();
    fs::write(root.path().join("dir/target"), b"inside").unwrap();
    let proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-1".into(),
            reason: "Edit after parent dir swap".into(),
            changes: vec![
                Change::Add {
                    path: "trigger".into(),
                    content: b"ok".to_vec(),
                },
                Change::Edit {
                    path: "dir/target".into(),
                    content: b"hijacked".to_vec(),
                },
            ],
        },
    )
    .unwrap();
    let result = run_with(&proposal, Decision::Approve, |context, file, plan| {
        let outcome = write(context, file, plan);
        if file.path == std::path::Path::new("trigger") {
            fs::rename(root.path().join("dir"), root.path().join("dir-old")).unwrap();
            fs::create_dir(root.path().join("dir")).unwrap();
            fs::write(root.path().join("dir/target"), b"replacement").unwrap();
        }
        outcome
    });
    assert!(result.is_err(), "replaced parent dir must abort edit");
    assert_eq!(
        fs::read(root.path().join("dir/target")).unwrap(),
        b"replacement"
    );
}

#[cfg(unix)]
#[test]
fn replaced_leaf_file_after_preflight_aborts_edit_and_remove() {
    let root = resolved_tempdir();
    fs::write(root.path().join("target"), b"inside").unwrap();
    let edit_proposal = Proposal::new(
        root.path(),
        Request {
            session_id: "session-1".into(),
            reason: "Edit after leaf swap".into(),
            changes: vec![
                Change::Add {
                    path: "trigger".into(),
                    content: b"ok".to_vec(),
                },
                Change::Edit {
                    path: "target".into(),
                    content: b"hijacked".to_vec(),
                },
            ],
        },
    )
    .unwrap();
    let edit_result = run_with(&edit_proposal, Decision::Approve, |context, file, plan| {
        let outcome = write(context, file, plan);
        if file.path == std::path::Path::new("trigger") {
            fs::remove_file(root.path().join("target")).unwrap();
            fs::write(root.path().join("target"), b"other").unwrap();
        }
        outcome
    });
    assert!(edit_result.is_err(), "replaced leaf must abort edit");
    assert_eq!(fs::read(root.path().join("target")).unwrap(), b"other");

    let remove_root = resolved_tempdir();
    fs::write(remove_root.path().join("target"), b"inside").unwrap();
    let remove_proposal = Proposal::new(
        remove_root.path(),
        Request {
            session_id: "session-2".into(),
            reason: "Remove after leaf swap".into(),
            changes: vec![
                Change::Add {
                    path: "trigger".into(),
                    content: b"ok".to_vec(),
                },
                Change::Remove {
                    path: "target".into(),
                },
            ],
        },
    )
    .unwrap();
    let remove_result = run_with(
        &remove_proposal,
        Decision::Approve,
        |context, file, plan| {
            let outcome = write(context, file, plan);
            if file.path == std::path::Path::new("trigger") {
                fs::remove_file(remove_root.path().join("target")).unwrap();
                fs::write(remove_root.path().join("target"), b"other").unwrap();
            }
            outcome
        },
    );
    assert!(remove_result.is_err(), "replaced leaf must abort remove");
    assert_eq!(
        fs::read(remove_root.path().join("target")).unwrap(),
        b"other"
    );
}
