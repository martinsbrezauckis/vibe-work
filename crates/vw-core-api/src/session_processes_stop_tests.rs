use super::*;

/// What a person reads when a process is still running after Stop is one plain sentence: no process ids, no list and
/// no internal wording. The ids that remain go to the log.
#[test]
fn a_process_still_running_after_stop_says_so_in_one_plain_sentence() {
    let error = still_running(&[4242, 4243]);
    assert_eq!(error.code, ErrorCode::Internal);
    assert_eq!(
        error.message,
        "The process is still running after Stop. Try Stop again."
    );
    assert!(!error.message.contains("4242") && !error.message.contains('['));
}
