//! Post-verification hold-swap barrier tests for working-tree mutations.
//!
//! Checks the OS refusal to displace a held Windows file and the Revert identity checks when
//! a Unix hold has already been swapped.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};

use crate::{Baseline, ChangesError, SessionDir, Target};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git").arg("-C").arg(repo).args(args).status();
    assert!(status.is_ok_and(|s| s.success()), "git {args:?}");
}

fn fixture(suffix: &str) -> (PathBuf, PathBuf, Baseline) {
    let base = std::env::temp_dir().join(format!(
        "vw-postverify-{suffix}-{}-{}",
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
    let Ok(session) = SessionDir::open(&data, "s") else {
        panic!("session open failed");
    };
    let Ok(baseline) = Baseline::take(repo_info, session) else {
        panic!("baseline take failed");
    };
    (base, repo, baseline)
}

fn find_hold_entry(dir: &Path) -> PathBuf {
    let Ok(entries) = std::fs::read_dir(dir) else {
        panic!("read_dir failed for {}", dir.display());
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".vw-revert-hold-"))
        })
        .collect();
    assert_eq!(found.len(), 1, "expected exactly one hold entry: {found:?}");
    found.remove(0)
}

fn spawn_hold_swapper(
    repo: PathBuf,
    replacement: &'static [u8],
) -> (Arc<Barrier>, Arc<Barrier>, std::thread::JoinHandle<PathBuf>) {
    let at_verify = Arc::new(Barrier::new(2));
    let swapped = Arc::new(Barrier::new(2));
    let at_verify_bg = Arc::clone(&at_verify);
    let swapped_bg = Arc::clone(&swapped);
    let handle = std::thread::spawn(move || {
        at_verify_bg.wait();
        let hold = find_hold_entry(&repo);
        let displaced = repo.join("displaced.txt");
        let renamed = std::fs::rename(&hold, &displaced);
        let swapped = if cfg!(windows) {
            renamed
        } else {
            renamed.and_then(|()| std::fs::write(&hold, replacement))
        };
        swapped_bg.wait();
        if cfg!(windows) {
            let Err(error) = swapped else {
                panic!("held entry was displaced by name");
            };
            eprintln!(
                "Held file rename refused: kind={:?}, raw_os_error={:?}",
                error.kind(),
                error.raw_os_error()
            );
            assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error:?}");
        } else {
            assert!(
                swapped.is_ok(),
                "fixture could not swap the hold: {swapped:?}"
            );
        }
        hold
    });
    (at_verify, swapped, handle)
}

fn assert_no_completed_hold_left(baseline: &Baseline, hold: &Path) {
    assert!(!hold.try_exists().unwrap());
    assert!(!hold.with_file_name("displaced.txt").try_exists().unwrap());
    match std::fs::read_dir(baseline.dir().holds_dir()) {
        Ok(mut entries) => assert!(entries.next().is_none(), "expected an empty hold journal"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("could not read the hold journal: {error}"),
    }
}

fn revert_file(baseline: &Baseline, name: &str, kept: &[String]) -> Result<(), ChangesError> {
    let Ok(diff) = crate::refresh(baseline) else {
        panic!("refresh failed");
    };
    let Some(entry) = diff.file(name) else {
        panic!("missing diff entry for {name}");
    };
    crate::review::revert(
        baseline,
        &Target::File {
            path: name.into(),
            blob: entry.blob.clone(),
        },
        kept,
    )
    .map(|_| ())
}

#[test]
fn write_refuses_cleanup_of_hold_swapped_before_final_entry_check() {
    let (base, repo, baseline) = fixture("write-swap");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
    let (at_verify, swapped, writer_thread) =
        spawn_hold_swapper(repo.clone(), b"innocent replacement\n");
    crate::files::AFTER_VERIFY_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            at_verify.wait();
            swapped.wait();
        }));
    });
    let result = revert_file(&baseline, "mod.txt", &[]);
    let Ok(hold_path) = writer_thread.join() else {
        panic!("swapper thread panicked");
    };
    if cfg!(windows) {
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(std::fs::read(repo.join("mod.txt")).unwrap(), b"old\n");
        assert_no_completed_hold_left(&baseline, &hold_path);
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    assert!(
        matches!(result, Err(ChangesError::Refused(ref message))
        if message == &format!(
            "Revert could not verify the previous copy of mod.txt at {}. Vibe Work left that file as it is. Check it before you remove it.",
            hold_path.file_name().unwrap().to_string_lossy()
        )),
        "post-verification hold failure must identify the hold: {result:?}"
    );
    assert_eq!(
        std::fs::read_dir(baseline.dir().holds_dir())
            .unwrap()
            .count(),
        1
    );
    assert_eq!(
        std::fs::read(&hold_path).ok(),
        Some(b"innocent replacement\n".to_vec()),
        "swapped replacement at hold path must not be deleted"
    );
    assert_eq!(
        std::fs::read(repo.join("displaced.txt")).ok(),
        Some(b"edited\n".to_vec())
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn delete_refuses_hold_swapped_before_final_entry_check() {
    let (base, repo, baseline) = fixture("delete-swap");
    assert!(std::fs::write(repo.join("added.txt"), b"added\n").is_ok());
    let (at_verify, swapped, writer_thread) =
        spawn_hold_swapper(repo.clone(), b"innocent replacement\n");
    crate::files::AFTER_VERIFY_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            at_verify.wait();
            swapped.wait();
        }));
    });
    let result = revert_file(&baseline, "added.txt", &["added.txt".into()]);
    let Ok(hold_path) = writer_thread.join() else {
        panic!("swapper thread panicked");
    };
    if cfg!(windows) {
        assert!(result.is_ok(), "{result:?}");
        assert!(!repo.join("added.txt").try_exists().unwrap());
        assert_no_completed_hold_left(&baseline, &hold_path);
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    assert!(
        result.is_err(),
        "post-verification hold swap on delete must fail closed: {result:?}"
    );
    assert_eq!(
        std::fs::read(&hold_path).ok(),
        Some(b"innocent replacement\n".to_vec()),
        "swapped replacement at hold path must not be deleted"
    );
    assert_eq!(
        std::fs::read(repo.join("displaced.txt")).ok(),
        Some(b"added\n".to_vec())
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn rename_back_refuses_hold_swapped_before_final_entry_check() {
    let (base, repo, baseline) = fixture("rename-swap");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
    let Ok(diff) = crate::refresh(&baseline) else {
        panic!("refresh failed");
    };
    let Some(entry) = diff.file("mod.txt").cloned() else {
        panic!("missing mod.txt");
    };
    let Ok(root) = crate::files::CheckedRoot::open(&repo, baseline.root_identity()) else {
        panic!("CheckedRoot::open failed");
    };
    let Ok(watch) = crate::files::Watch::new(
        &root,
        std::time::SystemTime::now(),
        &[b"mod.txt".as_slice()],
    ) else {
        panic!("Watch::new failed");
    };
    let expected = crate::files::Expected::new(&watch, "sha1", &entry);
    let (at_verify, swapped, writer_thread) =
        spawn_hold_swapper(repo.clone(), b"attacker replacement\n");
    crate::files::AFTER_VERIFY_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            at_verify.wait();
            swapped.wait();
        }));
    });
    let result = crate::files::rename_back_verified(&root, b"mod.txt", b"Mod.txt", &expected);
    let Ok(hold_path) = writer_thread.join() else {
        panic!("swapper thread panicked");
    };
    if cfg!(windows) {
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(std::fs::read(repo.join("Mod.txt")).unwrap(), b"edited\n");
        assert_no_completed_hold_left(&baseline, &hold_path);
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    assert!(
        result.is_err(),
        "post-verification hold swap on rename_back must fail closed: {result:?}"
    );
    assert_ne!(
        std::fs::read(repo.join("Mod.txt")).ok(),
        Some(b"attacker replacement\n".to_vec()),
        "this replacement was visible to the final entry check and must stay at the hold"
    );
    assert_eq!(
        std::fs::read(&hold_path).ok(),
        Some(b"attacker replacement\n".to_vec()),
        "swapped replacement at hold path must stay untouched"
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn restore_refuses_hold_swapped_before_final_entry_check() {
    let (base, repo, baseline) = fixture("restore-swap");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
    crate::files::AFTER_WRITE_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(|path| {
            assert!(std::fs::write(path, b"concurrent newer edit\n").is_ok());
        }));
    });
    let (at_verify, swapped, writer_thread) =
        spawn_hold_swapper(repo.clone(), b"attacker replacement\n");
    crate::files::AFTER_VERIFY_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            at_verify.wait();
            swapped.wait();
        }));
    });
    let result = revert_file(&baseline, "mod.txt", &[]);
    let Ok(hold_path) = writer_thread.join() else {
        panic!("swapper thread panicked");
    };
    if cfg!(windows) {
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "{result:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("mod.txt")).unwrap(),
            b"concurrent newer edit\n"
        );
        assert_no_completed_hold_left(&baseline, &hold_path);
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    assert!(
        matches!(result, Err(ChangesError::Refused(_))),
        "post-verification swap before restore_hold must fail closed with Refused: {result:?}"
    );
    assert_ne!(
        std::fs::read(repo.join("mod.txt")).ok(),
        Some(b"attacker replacement\n".to_vec()),
        "this replacement was visible to the final entry check and must stay at the hold"
    );
    assert_eq!(
        std::fs::read(&hold_path).ok(),
        Some(b"attacker replacement\n".to_vec())
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn normal_unlink_io_failure_keeps_and_reports_verified_hold() {
    for delete in [false, true] {
        let (base, repo, baseline) = fixture("unlink-io");
        let name = if delete { "added.txt" } else { "mod.txt" };
        let original = repo.join(name);
        let previous = b"previous bytes\n";
        assert!(std::fs::write(&original, previous).is_ok());
        let deletes = if delete {
            vec![name.into()]
        } else {
            Vec::new()
        };
        crate::files::FAIL_NEXT_HOLD_UNLINK.set(true);
        let result = revert_file(&baseline, name, &deletes);
        assert!(!crate::files::FAIL_NEXT_HOLD_UNLINK.get());
        let hold = find_hold_entry(&repo);
        let hold_name = hold.file_name().unwrap().to_string_lossy();
        let explanation = if delete {
            "could not be deleted during Revert"
        } else {
            "was reverted, but the previous copy could not be removed"
        };
        assert!(
            matches!(result, Err(ChangesError::Refused(ref message))
            if message == &format!(
                "{name} {explanation}. The previous item is kept at {hold_name}."
            )),
            "stopped cleanup must report the recorded hold: {result:?}"
        );
        assert_eq!(std::fs::read(hold).unwrap(), previous);
        if delete {
            assert!(!original.exists());
        } else {
            assert_eq!(std::fs::read(original).unwrap(), b"old\n");
        }
        assert_eq!(
            std::fs::read_dir(baseline.dir().holds_dir())
                .unwrap()
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[test]
fn successful_normal_write_delete_and_rename_resolve_the_journal() {
    let (base, repo, baseline) = fixture("journal-completed");
    assert!(std::fs::write(repo.join("mod.txt"), b"reviewed\n").is_ok());
    assert!(revert_file(&baseline, "mod.txt", &[]).is_ok());
    assert_eq!(std::fs::read(repo.join("mod.txt")).unwrap(), b"old\n");
    assert_eq!(
        std::fs::read_dir(baseline.dir().holds_dir())
            .unwrap()
            .count(),
        0
    );

    let added = repo.join("added.txt");
    assert!(std::fs::write(&added, b"reviewed\n").is_ok());
    assert!(revert_file(&baseline, "added.txt", &["added.txt".into()]).is_ok());
    assert!(!added.exists());
    assert_eq!(
        std::fs::read_dir(baseline.dir().holds_dir())
            .unwrap()
            .count(),
        0
    );

    assert!(std::fs::write(repo.join("mod.txt"), b"reviewed\n").is_ok());
    let diff = crate::refresh(&baseline).unwrap();
    let entry = diff.file("mod.txt").unwrap();
    let root = crate::files::CheckedRoot::open(&repo, baseline.root_identity()).unwrap();
    let watch = crate::files::Watch::new(
        &root,
        std::time::SystemTime::now(),
        &[b"mod.txt".as_slice()],
    )
    .unwrap();
    let expected = crate::files::Expected::for_baseline(&watch, &baseline, entry);
    assert!(crate::files::rename_back_verified(&root, b"mod.txt", b"Mod.txt", &expected).is_ok());
    assert_eq!(std::fs::read(repo.join("Mod.txt")).unwrap(), b"reviewed\n");
    assert_eq!(
        std::fs::read_dir(baseline.dir().holds_dir())
            .unwrap()
            .count(),
        0
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn failed_initial_placement_with_verified_original_resolves_guard() {
    use std::os::unix::fs::PermissionsExt as _;

    let (base, repo, baseline) = fixture("move-failure");
    let path = repo.join("added.txt");
    assert!(std::fs::write(&path, b"previous\n").is_ok());
    let parent = repo.clone();
    crate::files::AFTER_DELETE_CHECK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_| {
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        }));
    });
    let outcome = revert_file(&baseline, "added.txt", &["added.txt".into()]);
    std::fs::set_permissions(&repo, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(outcome, Err(ChangesError::Io { action: "hold", .. })),
        "{outcome:?}"
    );
    assert_eq!(std::fs::read(path).unwrap(), b"previous\n");
    assert_eq!(
        std::fs::read_dir(baseline.dir().holds_dir())
            .unwrap()
            .count(),
        0
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// Occupies `.vw-revert-aside-<pid>-<n>` for `0..count` with files that are not Vibe Work's
/// (a person's file, or an aside an earlier stopped run left under a reused process id).
#[cfg(target_os = "linux")]
fn occupy_aside_names(repo: &Path, count: u32) {
    for n in 0..count {
        let path = repo.join(format!(".vw-revert-aside-{}-{n}", std::process::id()));
        assert!(std::fs::write(path, format!("not ours {n}")).is_ok());
    }
}

#[cfg(target_os = "linux")]
fn repo_names_starting_with(repo: &Path, prefix: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(repo)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(prefix))
        .collect();
    names.sort();
    names
}

/// A taken aside name must not turn the first placement (the move into the hold) into "no
/// placement": Revert goes through, leaves no extra hold link and no recovery record, and does
/// not touch the files at the taken names.
#[cfg(target_os = "linux")]
#[test]
fn revert_with_taken_aside_names_leaves_no_orphan_hold_link() {
    const OCCUPIED: u32 = 32;
    let (base, repo, baseline) = fixture("aside-taken");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
    occupy_aside_names(&repo, OCCUPIED);
    let result = revert_file(&baseline, "mod.txt", &[]);
    assert!(result.is_ok(), "Revert must finish: {result:?}");
    assert_eq!(std::fs::read(repo.join("mod.txt")).unwrap(), b"old\n");
    assert_eq!(
        repo_names_starting_with(&repo, ".vw-revert-hold-"),
        Vec::<String>::new(),
        "an unrecorded hold link was left behind"
    );
    match std::fs::read_dir(baseline.dir().holds_dir()) {
        Ok(entries) => assert_eq!(entries.count(), 0, "recovery record left behind"),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
    let asides = repo_names_starting_with(&repo, ".vw-revert-aside-");
    assert_eq!(asides.len(), OCCUPIED as usize, "{asides:?}");
    for n in 0..OCCUPIED {
        let path = repo.join(format!(".vw-revert-aside-{}-{n}", std::process::id()));
        assert_eq!(
            std::fs::read(path).unwrap(),
            format!("not ours {n}").into_bytes()
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// When the cleanup after the link cannot finish at all, the hold link exists. Revert must keep
/// the recovery record that names it and report the hold, never retry under a new hold name.
#[cfg(target_os = "linux")]
#[test]
fn revert_with_every_aside_name_taken_keeps_one_recorded_hold() {
    // More names than any retry bound the cleanup may use.
    const OCCUPIED: u32 = 256;
    let (base, repo, baseline) = fixture("aside-all-taken");
    assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
    occupy_aside_names(&repo, OCCUPIED);
    let result = revert_file(&baseline, "mod.txt", &[]);
    assert!(
        matches!(result, Err(ChangesError::Refused(ref message)) if message.contains(".vw-revert-hold-")),
        "the error must name the hold: {result:?}"
    );
    let holds = repo_names_starting_with(&repo, ".vw-revert-hold-");
    assert_eq!(holds.len(), 1, "exactly one hold link expected: {holds:?}");
    assert_eq!(std::fs::read(repo.join(&holds[0])).unwrap(), b"edited\n");
    let records: Vec<PathBuf> = std::fs::read_dir(baseline.dir().holds_dir())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(
        records.len(),
        1,
        "one recovery record expected: {records:?}"
    );
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&records[0]).unwrap()).unwrap();
    assert_eq!(
        record["holdName"].as_str(),
        Some(holds[0].as_str()),
        "the record must describe the hold that exists"
    );
    // Nothing of the person's was removed or overwritten.
    assert_eq!(std::fs::read(repo.join("mod.txt")).unwrap(), b"edited\n");
    let _ = std::fs::remove_dir_all(&base);
}
