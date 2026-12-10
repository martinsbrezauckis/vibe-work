mod no_replace_tests {
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::{Baseline, ChangesError, SessionDir, Target};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn git(repo: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn no_replace_fixture(suffix: &str) -> (std::path::PathBuf, std::path::PathBuf, Baseline) {
        let base = std::env::temp_dir().join(format!(
            "vw-noreplace-{suffix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = base.join("repo");
        let data = base.join("data");
        assert!(std::fs::create_dir_all(&repo).is_ok());
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.name", "Example"]);
        git(&repo, &["config", "user.email", "example@example.test"]);
        assert!(std::fs::write(repo.join("notes.txt"), b"baseline\n").is_ok());
        assert!(std::fs::write(repo.join("mod.txt"), b"old\n").is_ok());
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "Start"]);
        assert!(crate::prepare_root(&data).is_ok());
        let repo_info = match crate::discover(&repo) {
            Ok(Some(info)) => info,
            other => panic!("repo discover failed: {other:?}"),
        };
        let session = match SessionDir::open(&data, "s") {
            Ok(session) => session,
            Err(err) => panic!("session open failed: {err}"),
        };
        let baseline = match Baseline::take(repo_info, session) {
            Ok(baseline) => baseline,
            Err(err) => panic!("baseline take failed: {err}"),
        };
        (base, repo, baseline)
    }

    fn revert_blob(baseline: &Baseline, name: &str, kept: &[String]) -> Result<(), ChangesError> {
        let diff = match crate::refresh(baseline) {
            Ok(diff) => diff,
            Err(err) => panic!("refresh failed: {err}"),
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

    /// The temporary entries Revert left in `repo` (the hold entries are not temporary entries).
    fn kept_temps(repo: &Path) -> Vec<std::path::PathBuf> {
        let mut found: Vec<_> = std::fs::read_dir(repo)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with(".vw-revert-") && !name.starts_with(".vw-revert-hold-")
            })
            .map(|e| e.path())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn restoring_a_deleted_file_keeps_an_unexpected_file_that_appears_before_final_rename() {
        let (base, repo, baseline) = no_replace_fixture("deleted");
        assert!(std::fs::remove_file(repo.join("notes.txt")).is_ok());
        crate::files::AFTER_WRITE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"unexpected new file\n").is_ok());
            }));
        });
        let result = revert_blob(&baseline, "notes.txt", &[]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "unexpected file must not be replaced: {result:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("notes.txt")).unwrap_or_default(),
            b"unexpected new file\n"
        );
        let left: Vec<String> = std::fs::read_dir(&repo)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        // Revert never removes a temporary entry on a failure path: it stays, and is the only one.
        assert_eq!(
            left.iter().filter(|n| n.starts_with(".vw-revert-")).count(),
            1,
            "{left:?}"
        );

        // Control: restoring an absent deleted file still succeeds, and reverting a modified file still replaces.
        assert!(std::fs::remove_file(repo.join("notes.txt")).is_ok());
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        // The kept temporary file shows up in Changes as a new file: the next Revert asks the person to confirm
        // its deletion (`ConfirmDeletes`), which this control gives.
        let confirmed: Vec<String> = left
            .iter()
            .filter(|n| n.starts_with(".vw-revert-"))
            .cloned()
            .collect();
        let restored = revert_blob(&baseline, "notes.txt", &confirmed);
        assert!(restored.is_ok(), "{restored:?}");
        assert_eq!(
            std::fs::read(repo.join("notes.txt")).unwrap_or_default(),
            b"baseline\n"
        );
        assert!(revert_blob(&baseline, "mod.txt", &[]).is_ok());
        assert_eq!(
            std::fs::read(repo.join("mod.txt")).unwrap_or_default(),
            b"old\n"
        );

        #[cfg(unix)]
        {
            assert!(std::fs::rename(repo.join("notes.txt"), repo.join("moved.txt")).is_ok());
            let outside = base.join("outside.txt");
            assert!(std::fs::write(&outside, b"outside\n").is_ok());
            crate::files::AFTER_WRITE_CHECK.with(|hook| {
                let outside = outside.clone();
                *hook.borrow_mut() = Some(Box::new(move |path| {
                    assert!(std::os::unix::fs::symlink(&outside, path).is_ok());
                }));
            });
            let renamed_res = revert_blob(&baseline, "moved.txt", &["moved.txt".into()]);
            assert!(
                matches!(renamed_res, Err(ChangesError::Stale { .. })),
                "unexpected symlink must not be replaced: {renamed_res:?}"
            );
            assert!(
                std::fs::symlink_metadata(repo.join("notes.txt"))
                    .is_ok_and(|meta| meta.file_type().is_symlink())
            );
            assert_eq!(std::fs::read(&outside).unwrap_or_default(), b"outside\n");
            assert!(repo.join("moved.txt").exists());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn existing_file_revert_keeps_concurrent_edit_after_prewrite_check() {
        let (base, repo, baseline) = no_replace_fixture("existing-write-edit");
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        crate::files::AFTER_WRITE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"concurrent newer edit\n").is_ok());
            }));
        });
        let result = revert_blob(&baseline, "mod.txt", &[]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "concurrent edit after prewrite check must not be overwritten: {result:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("mod.txt")).unwrap_or_default(),
            b"concurrent newer edit\n"
        );
        // Revert never removes a temporary entry on a failure path: the baseline bytes stay in it.
        let kept = kept_temps(&repo);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap_or_default(), b"old\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn existing_file_revert_keeps_swapped_symlink_after_prewrite_check() {
        let (base, repo, baseline) = no_replace_fixture("existing-write-symlink");
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        let outside = base.join("outside.txt");
        assert!(std::fs::write(&outside, b"outside\n").is_ok());
        crate::files::AFTER_WRITE_CHECK.with(|hook| {
            let outside = outside.clone();
            *hook.borrow_mut() = Some(Box::new(move |path| {
                assert!(std::fs::remove_file(path).is_ok());
                assert!(std::os::unix::fs::symlink(&outside, path).is_ok());
            }));
        });
        let result = revert_blob(&baseline, "mod.txt", &[]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "swapped symlink must not be replaced: {result:?}"
        );
        assert!(
            std::fs::symlink_metadata(repo.join("mod.txt"))
                .is_ok_and(|meta| meta.file_type().is_symlink())
        );
        assert_eq!(std::fs::read(&outside).unwrap_or_default(), b"outside\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hunk_revert_keeps_concurrent_edit_after_prewrite_check() {
        let (base, repo, baseline) = no_replace_fixture("hunk-write-edit");
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        let diff = crate::refresh(&baseline).unwrap();
        let entry = diff.file("mod.txt").unwrap();
        let hunk = entry.hunks.first().unwrap();
        crate::files::AFTER_WRITE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"concurrent hunk race\n").is_ok());
            }));
        });
        let result = crate::review::revert(
            &baseline,
            &Target::Hunk {
                path: "mod.txt".into(),
                blob: entry.blob.clone(),
                hunk_id: hunk.id.clone(),
            },
            &[],
        );
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "concurrent hunk edit must not be overwritten: {result:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("mod.txt")).unwrap_or_default(),
            b"concurrent hunk race\n"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn delete_revert_keeps_concurrent_edit_after_precheck() {
        let (base, repo, baseline) = no_replace_fixture("delete-edit");
        assert!(std::fs::write(repo.join("added.txt"), b"added\n").is_ok());
        crate::files::AFTER_DELETE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"newer user work\n").is_ok());
            }));
        });
        let result = revert_blob(&baseline, "added.txt", &["added.txt".into()]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "concurrent edit before delete must not be deleted: {result:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("added.txt")).unwrap_or_default(),
            b"newer user work\n"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn delete_revert_keeps_swapped_symlink_after_precheck() {
        let (base, repo, baseline) = no_replace_fixture("delete-symlink");
        assert!(std::fs::write(repo.join("added.txt"), b"added\n").is_ok());
        let outside = base.join("outside.txt");
        assert!(std::fs::write(&outside, b"outside\n").is_ok());
        crate::files::AFTER_DELETE_CHECK.with(|hook| {
            let outside = outside.clone();
            *hook.borrow_mut() = Some(Box::new(move |path| {
                assert!(std::fs::remove_file(path).is_ok());
                assert!(std::os::unix::fs::symlink(&outside, path).is_ok());
            }));
        });
        let result = revert_blob(&baseline, "added.txt", &["added.txt".into()]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "swapped symlink before delete must not be removed: {result:?}"
        );
        assert!(
            std::fs::symlink_metadata(repo.join("added.txt"))
                .is_ok_and(|meta| meta.file_type().is_symlink())
        );
        assert_eq!(std::fs::read(&outside).unwrap_or_default(), b"outside\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn delete_revert_keeps_hardlink_swap_with_same_bytes_after_precheck() {
        use std::os::unix::fs::MetadataExt as _;
        let (base, repo, baseline) = no_replace_fixture("delete-hardlink");
        assert!(std::fs::write(repo.join("added.txt"), b"added\n").is_ok());
        let other = repo.join("other-same.txt");
        assert!(std::fs::write(&other, b"added\n").is_ok());
        let other_ino = std::fs::symlink_metadata(&other).unwrap().ino();
        crate::files::AFTER_DELETE_CHECK.with(|hook| {
            let other = other.clone();
            *hook.borrow_mut() = Some(Box::new(move |path| {
                assert!(std::fs::remove_file(path).is_ok());
                assert!(std::fs::hard_link(&other, path).is_ok());
            }));
        });
        let result = revert_blob(&baseline, "added.txt", &["added.txt".into()]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "hard-link swap with identical bytes must not be unlinked: {result:?}"
        );
        assert_eq!(
            std::fs::symlink_metadata(repo.join("added.txt"))
                .unwrap()
                .ino(),
            other_ino
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn existing_file_revert_keeps_hardlink_swap_with_same_bytes_after_prewrite_check() {
        use std::os::unix::fs::MetadataExt as _;
        let (base, repo, baseline) = no_replace_fixture("existing-write-hardlink");
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        let other = repo.join("other-same.txt");
        assert!(std::fs::write(&other, b"edited\n").is_ok());
        let other_ino = std::fs::symlink_metadata(&other).unwrap().ino();
        crate::files::AFTER_WRITE_CHECK.with(|hook| {
            let other = other.clone();
            *hook.borrow_mut() = Some(Box::new(move |path| {
                assert!(std::fs::remove_file(path).is_ok());
                assert!(std::fs::hard_link(&other, path).is_ok());
            }));
        });
        let result = revert_blob(&baseline, "mod.txt", &[]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "hard-link swap with identical bytes must not be replaced: {result:?}"
        );
        assert_eq!(
            std::fs::symlink_metadata(repo.join("mod.txt"))
                .unwrap()
                .ino(),
            other_ino
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_revert_whose_target_vanished_before_the_hold_keeps_its_temporary_file() {
        let (base, repo, baseline) = no_replace_fixture("vanished-target");
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        crate::files::AFTER_WRITE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::remove_file(path).is_ok());
            }));
        });
        let result = revert_blob(&baseline, "mod.txt", &[]);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "a vanished target is stale: {result:?}"
        );
        assert!(!repo.join("mod.txt").exists());
        let kept = kept_temps(&repo);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap_or_default(), b"old\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hold_window_conflict_preserves_both_on_write() {
        let (base, repo, baseline) = no_replace_fixture("hold-conflict-write");
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        crate::files::AFTER_HOLD_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"concurrent arrival\n").is_ok());
            }));
        });
        let result = revert_blob(&baseline, "mod.txt", &[]);
        assert!(
            matches!(result, Err(ChangesError::Refused(ref msg)) if msg.contains(".vw-revert-hold-")),
            "conflict during hold window must preserve both and report held name: {result:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("mod.txt")).unwrap_or_default(),
            b"concurrent arrival\n"
        );
        let holds: Vec<_> = std::fs::read_dir(&repo)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".vw-revert-hold-")
            })
            .collect();
        assert_eq!(holds.len(), 1, "held working file must be preserved");
        assert_eq!(
            std::fs::read(holds[0].path()).unwrap_or_default(),
            b"edited\n"
        );
        // The baseline copy that was not placed stays: Revert never removes a temporary entry on a failure path.
        let unplaced = kept_temps(&repo);
        assert_eq!(unplaced.len(), 1, "{unplaced:?}");
        assert_eq!(std::fs::read(&unplaced[0]).unwrap_or_default(), b"old\n");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hold_window_conflict_preserves_both_on_delete() {
        let (base, repo, baseline) = no_replace_fixture("hold-conflict-delete");
        assert!(std::fs::write(repo.join("added.txt"), b"added\n").is_ok());
        crate::files::AFTER_DELETE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"edited before hold\n").is_ok());
            }));
        });
        crate::files::AFTER_HOLD_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"concurrent arrival\n").is_ok());
            }));
        });
        let result = revert_blob(&baseline, "added.txt", &["added.txt".into()]);
        assert!(
            matches!(result, Err(ChangesError::Refused(ref msg)) if msg.contains(".vw-revert-hold-")),
            "conflict during hold window must preserve both and report held name: {result:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("added.txt")).unwrap_or_default(),
            b"concurrent arrival\n"
        );
        let holds: Vec<_> = std::fs::read_dir(&repo)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".vw-revert-hold-")
            })
            .collect();
        assert_eq!(holds.len(), 1, "held edited file must be preserved");
        assert_eq!(
            std::fs::read(holds[0].path()).unwrap_or_default(),
            b"edited before hold\n"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rename_back_verified_rejects_swap_and_preserves_concurrent_target() {
        let (base, repo, baseline) = no_replace_fixture("rename-back-verified");
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        let diff = crate::refresh(&baseline).unwrap();
        let entry = diff.file("mod.txt").unwrap().clone();
        let root = crate::files::CheckedRoot::open(&repo, baseline.root_identity()).unwrap();
        let watch = crate::files::Watch::new(
            &root,
            std::time::SystemTime::now(),
            &[b"mod.txt".as_slice()],
        )
        .unwrap();
        let expected = crate::files::Expected::new(&watch, "sha1", &entry);

        // Concurrent swap before rename_back_verified holds the entry -> Stale, swapped entry kept.
        crate::files::AFTER_WRITE_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                assert!(std::fs::write(path, b"swapped before rename\n").is_ok());
            }));
        });
        let swapped = crate::files::rename_back_verified(&root, b"mod.txt", b"Mod.txt", &expected);
        assert!(
            matches!(swapped, Err(ChangesError::Stale { .. })),
            "{swapped:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("mod.txt")).unwrap_or_default(),
            b"swapped before rename\n"
        );

        // Concurrent arrival at destination during hold window -> Refused, both preserved.
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        let diff2 = crate::refresh(&baseline).unwrap();
        let entry2 = diff2.file("mod.txt").unwrap().clone();
        let watch2 = crate::files::Watch::new(
            &root,
            std::time::SystemTime::now(),
            &[b"mod.txt".as_slice()],
        )
        .unwrap();
        let expected2 = crate::files::Expected::new(&watch2, "sha1", &entry2);
        crate::files::AFTER_HOLD_CHECK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|path| {
                let target = path.parent().unwrap().join("Mod.txt");
                assert!(std::fs::write(target, b"concurrent target\n").is_ok());
            }));
        });
        let conflict =
            crate::files::rename_back_verified(&root, b"mod.txt", b"Mod.txt", &expected2);
        assert!(
            matches!(conflict, Err(ChangesError::Refused(ref msg)) if msg.contains(".vw-revert-hold-")),
            "{conflict:?}"
        );
        assert_eq!(
            std::fs::read(repo.join("Mod.txt")).unwrap_or_default(),
            b"concurrent target\n"
        );
        let holds: Vec<_> = std::fs::read_dir(&repo)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".vw-revert-hold-")
            })
            .collect();
        assert_eq!(holds.len(), 1);
        assert_eq!(
            std::fs::read(holds[0].path()).unwrap_or_default(),
            b"edited\n"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
