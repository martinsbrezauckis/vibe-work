use super::{Verdict, add_id, read_record, remove_id, verdict, write};
use crate::error::{CoreError, ErrorCode};

fn server_error(code: &str) -> CoreError {
    let mut error = CoreError::new(ErrorCode::ServerError, "refused");
    error.server_code = Some(code.to_owned());
    error
}

#[test]
fn only_a_not_found_answer_marks_a_chat_unsaved() {
    assert_eq!(verdict(Ok(())), Verdict::Saved);
    assert_eq!(verdict(Err(server_error("not_found"))), Verdict::Unsaved);
    assert_eq!(verdict(Err(server_error("stale_turn"))), Verdict::Unknown);
    assert_eq!(
        verdict(Err(CoreError::new(ErrorCode::Internal, "no server"))),
        Verdict::Unknown
    );
}

#[test]
fn the_record_round_trips_and_an_empty_list_removes_the_file() {
    let dir = std::env::temp_dir().join(format!("vw-unsaved-stores-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("started-sessions.json");
    assert_eq!(
        read_record(&file),
        Ok(Vec::new()),
        "a missing record reads as empty"
    );
    write(&file, &["a".to_owned(), "b".to_owned()]);
    assert_eq!(read_record(&file), Ok(vec!["a".to_owned(), "b".to_owned()]));
    std::fs::write(&file, b"not json").unwrap();
    assert!(
        read_record(&file).is_err(),
        "a damaged record is an error, not an empty list"
    );
    write(&file, &[]);
    assert!(!file.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

fn aside_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".bad-"))
        .collect()
}

#[test]
fn a_damaged_record_is_moved_aside_before_a_started_chat_is_recorded() {
    let dir = std::env::temp_dir().join(format!("vw-unsaved-damaged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("started-sessions.json");
    std::fs::write(&file, b"[\"old\", broken").unwrap();
    add_id(&file, "new");
    let aside = aside_files(&dir);
    assert_eq!(
        aside.len(),
        1,
        "the damaged record is kept beside: {aside:?}"
    );
    assert_eq!(std::fs::read(&aside[0]).unwrap(), b"[\"old\", broken");
    assert_eq!(read_record(&file), Ok(vec!["new".to_owned()]));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_damaged_record_stays_as_it_is_when_a_chat_is_forgotten() {
    let dir = std::env::temp_dir().join(format!("vw-unsaved-forget-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("started-sessions.json");
    std::fs::write(&file, b"[\"old\", broken").unwrap();
    remove_id(&file, "old");
    assert_eq!(std::fs::read(&file).unwrap(), b"[\"old\", broken");
    assert_eq!(aside_files(&dir).len(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}
