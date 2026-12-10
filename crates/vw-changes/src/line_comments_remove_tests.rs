//! A removal of a session's line comments that the file system refuses is reported, not taken for done.
//! Depends on the real store over a scratch folder and the removal failure seam; no repository.

use super::{File, LineComment, LineCommentError, LineCommentStore};
use crate::line_anchor::LineAnchor;

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("vw-line-comments-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A store holding one comment for `session`.
fn store_with_comment(dir: &std::path::Path, session: &str) -> LineCommentStore {
    let store = LineCommentStore::new(dir.to_path_buf());
    let file = File {
        version: 1,
        comments: vec![LineComment {
            id: format!("c-{session}"),
            path: "a.txt".to_owned(),
            lines: Vec::new(),
            anchor: LineAnchor {
                lines: Vec::new(),
                before: None,
                after: None,
                hint: 0,
            },
            text: format!("note of {session}"),
            created_ms: 1,
            sent_ms: None,
        }],
    };
    store.save(session, &file).unwrap();
    store
}

#[test]
fn a_session_removal_the_file_system_refuses_is_an_error_and_keeps_the_comments() {
    let dir = scratch("remove");
    let store = store_with_comment(&dir, "gone");
    store.fail_remove_for_test(true);
    let refused = store.remove_session("gone");
    store.fail_remove_for_test(false);
    assert!(
        matches!(refused, Err(LineCommentError::Io(_))),
        "{refused:?}"
    );
    assert_eq!(store.list("gone").len(), 1, "the comments are still there");
    assert!(store.remove_session("gone").is_ok());
    assert_eq!(store.list("gone").len(), 0);
    assert!(
        store.remove_session("never-existed").is_ok(),
        "a missing file is fine"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_hand_off_whose_old_file_cannot_be_removed_says_the_comments_are_in_both() {
    let dir = scratch("move");
    let store = store_with_comment(&dir, "old");
    store.fail_remove_for_test(true);
    let refused = store.move_session("old", "new");
    store.fail_remove_for_test(false);
    assert!(
        matches!(refused, Err(LineCommentError::OldFileRetained(_))),
        "{refused:?}"
    );
    let error = refused.unwrap_err().to_string();
    assert!(error.contains("old chat's file stays"), "{error}");
    assert_eq!(store.list("new").len(), 1, "the new chat has them");
    assert_eq!(store.list("old").len(), 1, "the old file stays");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn retrying_a_hand_off_keeps_one_copy_and_retries_the_unlink() {
    let dir = scratch("retry");
    let store = store_with_comment(&dir, "old");
    let previous = store_with_comment(&dir, "new").list("new");
    let original = store.list("old");
    store.fail_remove_for_test(true);
    assert!(matches!(
        store.move_session("old", "new"),
        Err(LineCommentError::OldFileRetained(_))
    ));
    let mut expected = previous;
    expected.extend(original.clone());
    assert_eq!(store.list("new"), expected);

    let marked = store.mark_sent("new", &[original[0].id.clone()]).unwrap();
    expected[1] = marked[0].clone();
    assert!(matches!(
        store.move_session("old", "new"),
        Err(LineCommentError::OldFileRetained(_))
    ));
    assert_eq!(store.list("old"), original);
    assert_eq!(store.list("new"), expected);

    store.fail_remove_for_test(false);
    assert_eq!(store.move_session("old", "new").unwrap(), 0);
    assert_eq!(store.list("old"), Vec::<LineComment>::new());
    assert_eq!(store.list("new"), expected);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_real_refusal_of_the_file_system_is_reported_too() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("real");
    let store = store_with_comment(&dir, "gone");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let refused = store.remove_session("gone");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(refused, Err(LineCommentError::Io(_))),
        "{refused:?}"
    );
    assert_eq!(store.list("gone").len(), 1, "the comments are still there");
    std::fs::remove_dir_all(&dir).unwrap();
}
