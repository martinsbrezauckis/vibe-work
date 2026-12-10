use super::*;

/// A command that runs `script` with the system shell, standing in for an opener program.
#[cfg(unix)]
fn opener(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);
    command
}

#[test]
fn the_person_reads_what_happened_and_where_the_folder_is() {
    let folder = Path::new("/data/vault");
    let spawn = RevealError::Spawn("No such file or directory (os error 2)".into()).plain(folder);
    assert_eq!(
        spawn,
        "The folder could not be opened because no file manager could be started. It is at /data/vault."
    );
    assert!(!spawn.contains("os error"), "no raw system text: {spawn}");
    for other in [
        RevealError::NotAFolder("/data/vault".into()),
        RevealError::NotLocal("/data/vault".into()),
    ] {
        assert_eq!(
            other.plain(folder),
            "The folder could not be opened. It is at /data/vault."
        );
    }
}

#[cfg(unix)]
#[test]
fn an_opener_that_exits_with_an_error_at_once_is_a_failure() {
    // No desktop session: xdg-open exits with an error and nothing opens. The person must be told.
    let result = launch(opener("exit 3"), Some(Duration::from_secs(5)));
    assert!(matches!(result, Err(RevealError::Spawn(_))), "{result:?}");
}

#[cfg(unix)]
#[test]
fn an_opener_that_hands_the_folder_over_and_exits_cleanly_is_a_success() {
    launch(opener("exit 0"), Some(Duration::from_secs(5))).unwrap();
}

#[cfg(unix)]
#[test]
fn an_opener_that_keeps_running_counts_as_started_and_does_not_hold_the_caller() {
    let begun = Instant::now();
    launch(opener("sleep 3"), Some(Duration::from_millis(100))).unwrap();
    assert!(
        begun.elapsed() < Duration::from_secs(2),
        "{:?}",
        begun.elapsed()
    );
}

#[cfg(unix)]
#[test]
fn a_missing_opener_program_is_a_failure() {
    let result = launch(
        Command::new("/nonexistent/vw-file-manager"),
        Some(Duration::from_secs(5)),
    );
    assert!(matches!(result, Err(RevealError::Spawn(_))), "{result:?}");
}

#[cfg(unix)]
#[test]
fn an_unwatched_opener_is_never_judged_by_its_exit_status() {
    // Explorer exits with 1 even when it showed the folder.
    launch(opener("exit 1"), None).unwrap();
}
