//! Crash-recovery tests for interrupted Revert operations that leave entries in hold state.
//!
//! Spawns a subprocess that aborts between `move_to_hold` and placement/deletion, then verifies
//! recovery on the next open, refresh, baseline start, and revert without blindly deleting
//! unrelated files.

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Baseline, ChangesError, Loaded, SessionDir, Target};

static NEXT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static FAIL_NEXT_HANDLE_STAT: Cell<bool> = const { Cell::new(false) };
    static NEXT_HANDLE_STAT: Cell<Option<vw_platform::fs_no_replace::EntryStat>> = const { Cell::new(None) };
}

pub(super) fn stat_handle(file: &File) -> io::Result<vw_platform::fs_no_replace::EntryStat> {
    if FAIL_NEXT_HANDLE_STAT.with(|fail| fail.replace(false)) {
        return Err(io::Error::other("injected recovery handle stat failure"));
    }
    if let Some(stat) = NEXT_HANDLE_STAT.take() {
        return Ok(stat);
    }
    vw_platform::fs_no_replace::stat_handle(file)
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git").arg("-C").arg(repo).args(args).status();
    assert!(status.is_ok_and(|s| s.success()), "git {args:?}");
}

fn setup_repo(suffix: &str) -> (PathBuf, PathBuf, PathBuf, Baseline) {
    let base = std::env::temp_dir().join(format!(
        "vw-hold-crash-{suffix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let repo = base.join("repo");
    let data = base.join("data");
    assert!(std::fs::create_dir_all(&repo).is_ok());
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Example"]);
    git(&repo, &["config", "user.email", "example@example.test"]);
    assert!(std::fs::write(repo.join("mod.txt"), b"old\n").is_ok());
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "Start"]);
    assert!(crate::prepare_root(&data).is_ok());
    let Ok(Some(repo_info)) = crate::discover(&repo) else {
        panic!("repo discover failed");
    };
    let Ok(session) = SessionDir::open(&data, "s1") else {
        panic!("session open failed");
    };
    let Ok(baseline) = Baseline::take(repo_info, session) else {
        panic!("baseline take failed");
    };
    (base, repo, data, baseline)
}

fn spawn_crash_between_hold_and_place(repo: &Path, data: &Path, target_file: &str) -> String {
    let Ok(exe) = std::env::current_exe() else {
        panic!("current_exe failed");
    };
    let output = Command::new(exe)
        .arg("--exact")
        .arg("hold_recovery_tests::crash_helper_abort_after_hold")
        .arg("--nocapture")
        .env("VW_HOLD_CRASH_REPO", repo)
        .env("VW_HOLD_CRASH_DATA", data)
        .env("VW_HOLD_CRASH_TARGET", target_file)
        .output();
    let Ok(output) = output else {
        panic!("failed to spawn crash helper");
    };
    let diag = format!(
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !output.status.success(),
        "crash helper should abort abnormally: {diag}"
    );
    diag
}

#[test]
fn crash_helper_abort_after_hold() {
    let Some(repo) = std::env::var_os("VW_HOLD_CRASH_REPO") else {
        return;
    };
    let Some(data) = std::env::var_os("VW_HOLD_CRASH_DATA") else {
        return;
    };
    let Some(target) = std::env::var_os("VW_HOLD_CRASH_TARGET") else {
        return;
    };
    let repo = PathBuf::from(repo);
    let data = PathBuf::from(data);
    let target = target.to_string_lossy().into_owned();
    if let Err(err) = crate::prepare_root(&data) {
        panic!("prepare_root failed in crash helper: {err}");
    }
    let repo_info = match crate::discover(&repo) {
        Ok(Some(info)) => info,
        other => panic!("discover failed in crash helper: {other:?}"),
    };
    let Ok(session) = SessionDir::open(&data, "s1") else {
        panic!("session open failed in crash helper");
    };
    let Loaded::Ready(baseline) = Baseline::open(repo_info, session) else {
        panic!("baseline open failed in crash helper");
    };
    let Ok(diff) = crate::refresh(&baseline) else {
        panic!("refresh failed in crash helper");
    };
    let Some(entry) = diff.file(&target) else {
        panic!("missing diff entry for {target}");
    };
    let deletes = if entry.status == crate::FileStatus::Added {
        vec![target.clone()]
    } else {
        Vec::new()
    };
    crate::files::AFTER_HOLD_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|_| {
            std::process::abort();
        }));
    });
    let res = crate::review::revert(
        &baseline,
        &Target::File {
            path: target,
            blob: entry.blob.clone(),
        },
        &deletes,
    );
    panic!("crash helper did not abort: {res:?}");
}

fn hold_entries(repo: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(repo) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".vw-revert-hold-"))
        })
        .collect()
}

#[test]
fn crash_between_hold_and_place_recovers_on_next_open_and_refresh() {
    let (base, repo, data, _baseline) = setup_repo("open-recover");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited before crash\n").is_ok());
    // Foreign file matching pattern must never be touched by recovery.
    assert!(std::fs::write(repo.join(".vw-revert-hold-999999-999.tmp"), b"foreign\n").is_ok());

    let diag = spawn_crash_between_hold_and_place(&repo, &data, "mod.txt");
    assert!(
        !repo.join("mod.txt").exists(),
        "original file should be absent right after crash; {diag}"
    );
    let holds = hold_entries(&repo);
    assert_eq!(
        holds.len(),
        2,
        "expected crashed hold + foreign entry: {holds:?}"
    );

    let Ok(Some(repo_info)) = crate::discover(&repo) else {
        panic!("discover failed");
    };
    let Ok(session) = SessionDir::open(&data, "s1") else {
        panic!("session open failed");
    };
    let Loaded::Ready(reopened) = Baseline::open(repo_info, session) else {
        panic!("reopen failed");
    };
    let Ok(diff) = crate::refresh(&reopened) else {
        panic!("refresh failed");
    };
    assert_eq!(
        std::fs::read(repo.join("mod.txt")).ok(),
        Some(b"edited before crash\n".to_vec()),
        "stranded hold entry must be restored to original path"
    );
    let remaining_holds = hold_entries(&repo);
    assert_eq!(
        remaining_holds,
        vec![repo.join(".vw-revert-hold-999999-999.tmp")],
        "only the foreign unrecorded file may remain"
    );
    assert_eq!(
        std::fs::read(repo.join(".vw-revert-hold-999999-999.tmp")).ok(),
        Some(b"foreign\n".to_vec())
    );
    assert!(
        diff.file("mod.txt").is_some(),
        "restored modified file must still appear in diff"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn failed_post_open_stat_keeps_and_reports_hold_until_reopen() {
    let (base, repo, data, baseline) = setup_repo("post-open-stat");
    let original = repo.join("mod.txt");
    let bytes = b"edited before interrupted revert\n";
    assert!(std::fs::write(&original, bytes).is_ok());
    let diag = spawn_crash_between_hold_and_place(&repo, &data, "mod.txt");
    assert!(!original.exists(), "{diag}");
    let holds = hold_entries(&repo);
    assert_eq!(holds.len(), 1, "{diag}");
    let Some(hold_name) = holds[0].file_name().and_then(|name| name.to_str()) else {
        panic!("missing hold name: {diag}");
    };

    FAIL_NEXT_HANDLE_STAT.set(true);
    let notes = crate::hold_recovery::recover_notes(
        &baseline.repo().root,
        baseline.root_identity(),
        baseline.dir(),
    );
    assert!(
        !FAIL_NEXT_HANDLE_STAT.get(),
        "handle stat was never reached"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.contains(hold_name) && note.contains("mod.txt")),
        "post-open stat failure must retain and report the hold: {notes:?}"
    );
    let journal = baseline.dir().holds_dir();
    assert!(std::fs::read_dir(&journal).is_ok_and(|mut entries| entries.any(|e| e.is_ok())));
    assert_eq!(
        std::fs::read(&holds[0]).ok().as_deref(),
        Some(bytes.as_slice())
    );
    assert!(!original.exists());

    reopen_and_refresh(&repo, &data);
    assert_eq!(
        std::fs::read(original).ok().as_deref(),
        Some(bytes.as_slice())
    );
    assert_eq!(hold_entries(&repo), Vec::<PathBuf>::new());
    assert!(std::fs::read_dir(journal).is_ok_and(|mut entries| entries.next().is_none()));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn crash_during_delete_restores_added_file_and_cleans_no_foreign_files() {
    let (base, repo, data, _baseline) = setup_repo("delete-recover");
    assert!(std::fs::write(repo.join("added.txt"), b"added before crash\n").is_ok());

    spawn_crash_between_hold_and_place(&repo, &data, "added.txt");
    assert!(!repo.join("added.txt").exists());
    assert_eq!(hold_entries(&repo).len(), 1);

    let Ok(Some(repo_info)) = crate::discover(&repo) else {
        panic!("discover failed");
    };
    let Ok(session) = SessionDir::open(&data, "s1") else {
        panic!("session open failed");
    };
    let Loaded::Ready(reopened) = Baseline::open(repo_info, session) else {
        panic!("reopen failed");
    };
    let Ok(diff) = crate::refresh(&reopened) else {
        panic!("refresh failed");
    };
    assert_eq!(
        std::fs::read(repo.join("added.txt")).ok(),
        Some(b"added before crash\n".to_vec()),
        "interrupted delete must restore added file before verification completes"
    );
    assert_eq!(hold_entries(&repo), Vec::<PathBuf>::new());
    assert!(diff.file("added.txt").is_some());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn crash_between_hold_and_place_recovers_on_new_session_start() {
    let (base, repo, data, _baseline) = setup_repo("start-recover");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited before crash\n").is_ok());

    spawn_crash_between_hold_and_place(&repo, &data, "mod.txt");
    assert!(!repo.join("mod.txt").exists());

    let Ok(Some(repo_info)) = crate::discover(&repo) else {
        panic!("discover failed");
    };
    let Ok(new_session) = SessionDir::open(&data, "s2") else {
        panic!("new session open failed");
    };
    let Ok(_started) = Baseline::take(repo_info, new_session) else {
        panic!("new baseline take failed");
    };
    assert_eq!(
        std::fs::read(repo.join("mod.txt")).ok(),
        Some(b"edited before crash\n".to_vec()),
        "new session start for the folder must recover stranded hold before scanning"
    );
    assert_eq!(
        hold_entries(&repo),
        Vec::<PathBuf>::new(),
        "recovered hold entry should no longer remain"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn crash_recovery_keeps_hold_and_tells_person_when_original_path_is_occupied() {
    let (base, repo, data, _baseline) = setup_repo("occupied-recover");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited before crash\n").is_ok());

    spawn_crash_between_hold_and_place(&repo, &data, "mod.txt");
    assert!(!repo.join("mod.txt").exists());
    let holds = hold_entries(&repo);
    assert_eq!(holds.len(), 1);
    let hold_name = holds[0]
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();

    // Another file appears at mod.txt before recovery runs.
    assert!(std::fs::write(repo.join("mod.txt"), b"newer replacement\n").is_ok());

    let Ok(Some(repo_info)) = crate::discover(&repo) else {
        panic!("discover failed");
    };
    let Ok(session) = SessionDir::open(&data, "s1") else {
        panic!("session open failed");
    };
    let Loaded::Ready(reopened) = Baseline::open(repo_info, session) else {
        panic!("reopen failed");
    };
    let Ok(diff) = crate::refresh(&reopened) else {
        panic!("refresh failed");
    };
    assert_eq!(
        std::fs::read(repo.join("mod.txt")).ok(),
        Some(b"newer replacement\n".to_vec()),
        "recovery must never overwrite an existing file at original path"
    );
    assert_eq!(
        std::fs::read(&holds[0]).ok(),
        Some(b"edited before crash\n".to_vec()),
        "stranded hold bytes must be kept when original path is occupied"
    );
    assert!(
        diff.notes
            .iter()
            .any(|note| note.contains("mod.txt") && note.contains(&hold_name)),
        "diff notes must tell the person where the kept bytes are: {:?}",
        diff.notes
    );

    // Reverting that same file while the stranded hold exists also preserves both and reports Refused.
    if let Some(entry) = diff.file("mod.txt") {
        let rev = crate::review::revert(
            &reopened,
            &Target::File {
                path: "mod.txt".into(),
                blob: entry.blob.clone(),
            },
            &[],
        );
        assert!(
            matches!(rev, Err(ChangesError::Refused(ref msg)) if msg.contains(&hold_name)),
            "revert on occupied recovery target should report kept hold path: {rev:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("mod.txt")).ok(),
            Some(b"newer replacement\n".to_vec())
        );
        assert_eq!(
            std::fs::read(&holds[0]).ok(),
            Some(b"edited before crash\n".to_vec())
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
struct RestoreModeGuard {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestoreModeGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

fn reopen_and_refresh(repo: &Path, data: &Path) -> (Baseline, crate::Diff) {
    let Ok(Some(repo_info)) = crate::discover(repo) else {
        panic!("discover failed");
    };
    let Ok(session) = SessionDir::open(data, "s1") else {
        panic!("session open failed");
    };
    let Loaded::Ready(reopened) = Baseline::open(repo_info, session) else {
        panic!("reopen failed");
    };
    let Ok(diff) = crate::refresh(&reopened) else {
        panic!("refresh failed");
    };
    (*reopened, diff)
}

#[test]
fn conflict_then_reopen_restores_hold_when_original_path_is_free() {
    let (base, repo, data, baseline) = setup_repo("conflict-reopen-free");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited before conflict\n").is_ok());
    let Ok(diff) = crate::refresh(&baseline) else {
        panic!("refresh failed");
    };
    let Some(entry) = diff.file("mod.txt") else {
        panic!("missing mod.txt");
    };

    crate::files::AFTER_HOLD_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|path| {
            assert!(std::fs::write(path, b"concurrent arrival\n").is_ok());
        }));
    });
    let res = crate::review::revert(
        &baseline,
        &Target::File {
            path: "mod.txt".into(),
            blob: entry.blob.clone(),
        },
        &[],
    );
    assert!(
        matches!(res, Err(ChangesError::Refused(ref msg)) if msg.contains(".vw-revert-hold-")),
        "conflict must report held path: {res:?}"
    );
    assert_eq!(hold_entries(&repo).len(), 1);

    // Original path becomes free before reopening.
    assert!(std::fs::remove_file(repo.join("mod.txt")).is_ok());
    let (_reopened, reopened_diff) = reopen_and_refresh(&repo, &data);

    assert_eq!(
        std::fs::read(repo.join("mod.txt")).ok(),
        Some(b"edited before conflict\n".to_vec()),
        "kept hold after normal conflict must be restored when original path is free on reopen"
    );
    assert_eq!(hold_entries(&repo), Vec::<PathBuf>::new());
    assert!(reopened_diff.file("mod.txt").is_some());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn conflict_then_reopen_keeps_and_reports_hold_when_original_path_is_occupied() {
    let (base, repo, data, baseline) = setup_repo("conflict-reopen-occupied");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited before conflict\n").is_ok());
    let Ok(diff) = crate::refresh(&baseline) else {
        panic!("refresh failed");
    };
    let Some(entry) = diff.file("mod.txt") else {
        panic!("missing mod.txt");
    };

    crate::files::AFTER_HOLD_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|path| {
            assert!(std::fs::write(path, b"concurrent arrival\n").is_ok());
        }));
    });
    let res = crate::review::revert(
        &baseline,
        &Target::File {
            path: "mod.txt".into(),
            blob: entry.blob.clone(),
        },
        &[],
    );
    assert!(
        matches!(res, Err(ChangesError::Refused(ref msg)) if msg.contains(".vw-revert-hold-")),
        "conflict must report held path: {res:?}"
    );
    let holds = hold_entries(&repo);
    assert_eq!(holds.len(), 1);
    let hold_name = holds[0]
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();

    let (reopened, reopened_diff) = reopen_and_refresh(&repo, &data);
    assert_eq!(
        std::fs::read(repo.join("mod.txt")).ok(),
        Some(b"concurrent arrival\n".to_vec())
    );
    assert_eq!(
        std::fs::read(&holds[0]).ok(),
        Some(b"edited before conflict\n".to_vec())
    );
    assert!(
        reopened_diff
            .notes
            .iter()
            .any(|note| note.contains("mod.txt") && note.contains(&hold_name)),
        "reopen diff notes must report kept hold from normal conflict: {:?}",
        reopened_diff.notes
    );
    if let Some(reopened_entry) = reopened_diff.file("mod.txt") {
        let rev = crate::review::revert(
            &reopened,
            &Target::File {
                path: "mod.txt".into(),
                blob: reopened_entry.blob.clone(),
            },
            &[],
        );
        assert!(
            matches!(rev, Err(ChangesError::Refused(ref msg)) if msg.contains(&hold_name)),
            "revert while hold conflict remains must refuse with hold name: {rev:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn failed_restore_keeps_record_reports_location_and_recovers_on_reopen() {
    use std::os::unix::fs::PermissionsExt as _;

    let base = std::env::temp_dir().join(format!(
        "vw-hold-failed-restore-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let repo = base.join("repo");
    let data = base.join("data");
    assert!(std::fs::create_dir_all(repo.join("sub")).is_ok());
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Example"]);
    git(&repo, &["config", "user.email", "example@example.test"]);
    assert!(std::fs::write(repo.join("sub/mod.txt"), b"old\n").is_ok());
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "Start"]);
    assert!(crate::prepare_root(&data).is_ok());
    let Ok(Some(repo_info)) = crate::discover(&repo) else {
        panic!("repo discover failed");
    };
    let Ok(session) = SessionDir::open(&data, "s1") else {
        panic!("session open failed");
    };
    let Ok(baseline) = Baseline::take(repo_info, session) else {
        panic!("baseline take failed");
    };

    assert!(std::fs::write(repo.join("sub/mod.txt"), b"edited before mismatch\n").is_ok());
    let Ok(diff) = crate::refresh(&baseline) else {
        panic!("refresh failed");
    };
    let Some(entry) = diff.file("sub/mod.txt") else {
        panic!("missing sub/mod.txt");
    };

    let sub_dir = repo.join("sub");
    let _mode_guard = RestoreModeGuard {
        path: sub_dir.clone(),
        mode: 0o755,
    };
    crate::files::AFTER_WRITE_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|path| {
            assert!(std::fs::write(path, b"concurrent edit\n").is_ok());
        }));
    });
    let sub_for_hook = sub_dir.clone();
    crate::files::AFTER_VERIFY_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            assert!(
                std::fs::set_permissions(&sub_for_hook, std::fs::Permissions::from_mode(0o555))
                    .is_ok()
            );
        }));
    });

    let res = crate::review::revert(
        &baseline,
        &Target::File {
            path: "sub/mod.txt".into(),
            blob: entry.blob.clone(),
        },
        &[],
    );
    assert!(std::fs::set_permissions(&sub_dir, std::fs::Permissions::from_mode(0o755)).is_ok());

    assert!(
        matches!(res, Err(ref err) if err.to_string().contains(".vw-revert-hold-")),
        "failed restore leaving hold behind must name kept hold file: {res:?}"
    );
    assert!(!repo.join("sub/mod.txt").exists());
    assert_eq!(hold_entries(&sub_dir).len(), 1);

    let (_reopened, reopened_diff) = reopen_and_refresh(&repo, &data);
    assert_eq!(
        std::fs::read(repo.join("sub/mod.txt")).ok(),
        Some(b"concurrent edit\n".to_vec()),
        "hold left by failed restore must be recovered on reopen"
    );
    assert_eq!(hold_entries(&sub_dir), Vec::<PathBuf>::new());
    assert!(reopened_diff.file("sub/mod.txt").is_some());
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn failed_hold_open_after_rename_keeps_record_reports_location_and_recovers_on_reopen() {
    use std::os::unix::fs::PermissionsExt as _;

    let (base, repo, data, baseline) = setup_repo("failed-hold-open");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited before failed open\n").is_ok());
    let Ok(diff) = crate::refresh(&baseline) else {
        panic!("refresh failed");
    };
    let Some(entry) = diff.file("mod.txt") else {
        panic!("missing mod.txt");
    };

    let repo_for_hook = repo.clone();
    crate::files::AFTER_HOLD_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            let holds = hold_entries(&repo_for_hook);
            assert_eq!(holds.len(), 1);
            assert!(
                std::fs::set_permissions(&holds[0], std::fs::Permissions::from_mode(0o000)).is_ok()
            );
        }));
    });

    let res = crate::review::revert(
        &baseline,
        &Target::File {
            path: "mod.txt".into(),
            blob: entry.blob.clone(),
        },
        &[],
    );
    let holds = hold_entries(&repo);
    assert_eq!(holds.len(), 1);
    let _mode_guard = RestoreModeGuard {
        path: holds[0].clone(),
        mode: 0o644,
    };
    let hold_name = holds[0]
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();

    assert!(
        matches!(res, Err(ref err) if err.to_string().contains(&hold_name)),
        "failed hold-open after rename must name kept hold file: {res:?}"
    );
    assert!(!repo.join("mod.txt").exists());

    // Even while the hold file is still unreadable, reopen keeps its record and recovery reports it.
    let Ok(repo_file) = std::fs::File::open(&repo) else {
        panic!("open repo failed");
    };
    let Ok((root_id, _)) = vw_platform::final_path::identity(&repo_file) else {
        panic!("repo identity failed");
    };
    let Ok(locked_session) = SessionDir::open(&data, "s1") else {
        panic!("session open failed");
    };
    let locked_notes =
        crate::hold_recovery::recover_notes(&repo, root_id.components(), &locked_session);
    assert!(
        locked_notes
            .iter()
            .any(|note| note.contains("mod.txt") && note.contains(&hold_name)),
        "unreadable hold must be kept and reported on recovery: {locked_notes:?}"
    );
    let Ok(Some(locked_repo_info)) = crate::discover(&repo) else {
        panic!("discover failed");
    };
    assert!(matches!(
        Baseline::open(locked_repo_info, locked_session),
        Loaded::Ready(_)
    ));

    // Once readable again, reopen recovers it to the original path.
    assert!(std::fs::set_permissions(&holds[0], std::fs::Permissions::from_mode(0o644)).is_ok());
    let (_reopened, reopened_diff) = reopen_and_refresh(&repo, &data);
    assert_eq!(
        std::fs::read(repo.join("mod.txt")).ok(),
        Some(b"edited before failed open\n".to_vec()),
        "hold left by failed open must be restored once readable on reopen"
    );
    assert_eq!(hold_entries(&repo), Vec::<PathBuf>::new());
    assert!(reopened_diff.file("mod.txt").is_some());
    let _ = std::fs::remove_dir_all(&base);
}

#[path = "hold_recovery_exit_tests.rs"]
mod exits;

#[test]
fn revert_refuses_a_hold_path_with_an_unresolved_record() {
    let (base, repo, data, _baseline) = setup_repo("held-target");
    let original = repo.join("mod.txt");
    let bytes = b"previously edited bytes\n";
    assert!(std::fs::write(&original, bytes).is_ok());
    spawn_crash_between_hold_and_place(&repo, &data, "mod.txt");
    // The occupied original makes the held path an unresolved recovery target.
    assert!(std::fs::write(&original, b"independent entry\n").is_ok());
    let holds = hold_entries(&repo);
    assert_eq!(holds.len(), 1);
    let hold = &holds[0];
    let hold_name = hold.file_name().unwrap().to_str().unwrap();
    let (reopened, diff) = reopen_and_refresh(&repo, &data);
    let entry = diff.file(hold_name).unwrap();
    let result = crate::review::revert(
        &reopened,
        &Target::File {
            path: hold_name.into(),
            blob: entry.blob.clone(),
        },
        &[hold_name.into()],
    );
    let hold_bytes = std::fs::read(hold);
    let _ = std::fs::remove_dir_all(&base);
    assert!(
        matches!(result, Err(ChangesError::Refused(ref message))
        if message == &format!(
            "{hold_name} holds a previous copy of mod.txt from an interrupted Revert because mod.txt already exists. Both were kept."
        )),
        "revert must preserve the recorded hold: {result:?}"
    );
    assert_eq!(hold_bytes.unwrap(), bytes);
}
