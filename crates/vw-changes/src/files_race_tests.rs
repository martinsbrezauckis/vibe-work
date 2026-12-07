//! Revert must not follow a parent directory substituted after its safety check.
#[cfg(unix)]
mod unix {
    use super::super::{CheckedRoot, delete_after_check, write_after_check};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Fixture {
        base: PathBuf,
        root: PathBuf,
        outside: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let base = std::env::temp_dir().join(format!(
                "vw-revert-race-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let root = base.join("root");
            let outside = base.join("outside");
            std::fs::create_dir_all(root.join("dir")).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(root.join("dir/file"), "inside").unwrap();
            std::fs::write(outside.join("file"), "outside").unwrap();
            Self {
                base,
                root,
                outside,
            }
        }
        fn checked_root(&self) -> CheckedRoot {
            let file = std::fs::File::open(&self.root).unwrap();
            let (identity, _) = vw_platform::final_path::identity(&file).unwrap();
            CheckedRoot::open(&self.root, identity.components()).unwrap()
        }
        fn swap(&self) {
            std::fs::rename(self.root.join("dir"), self.root.join("moved")).unwrap();
            std::os::unix::fs::symlink(&self.outside, self.root.join("dir")).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn replaced_parent_cannot_redirect_a_delete() {
        let f = Fixture::new();
        let root = f.checked_root();
        let _ = delete_after_check(&root, b"dir/file", || f.swap());
        assert_eq!(std::fs::read(f.outside.join("file")).unwrap(), b"outside");
    }

    #[test]
    fn replaced_parent_cannot_redirect_a_write() {
        let f = Fixture::new();
        let root = f.checked_root();
        let _ = write_after_check(&root, b"dir/file", b"replacement", "100644", false, || {
            f.swap();
        });
        assert_eq!(std::fs::read(f.outside.join("file")).unwrap(), b"outside");
    }

    #[test]
    fn failed_replacement_removes_only_its_own_temporary_file() {
        let f = Fixture::new();
        let root = f.checked_root();
        std::fs::write(f.root.join("dir/.vw-keep.tmp"), "the person's").unwrap();
        // A folder appears at the leaf after the check, so the final rename fails.
        let result = write_after_check(&root, b"dir/file", b"replacement", "100644", false, || {
            std::fs::remove_file(f.root.join("dir/file")).unwrap();
            std::fs::create_dir(f.root.join("dir/file")).unwrap();
        });
        assert!(result.is_err());
        let left: Vec<String> = std::fs::read_dir(f.root.join("dir"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !left.iter().any(|n| n.starts_with(".vw-revert-")),
            "{left:?}"
        );
        assert!(left.contains(&".vw-keep.tmp".to_string()));
    }

    #[test]
    fn failure_after_the_exclusive_create_removes_the_temporary_file() {
        let f = Fixture::new();
        let root = f.checked_root();
        std::fs::write(f.root.join("dir/.vw-keep.tmp"), "the person's").unwrap();
        crate::files::FAIL_FILL.with(|flag| flag.set(true));
        let result = write_after_check(&root, b"dir/file", b"replacement", "100644", false, || {});
        crate::files::FAIL_FILL.with(|flag| flag.set(false));
        assert!(result.is_err());
        let left: Vec<String> = std::fs::read_dir(f.root.join("dir"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !left.iter().any(|n| n.starts_with(".vw-revert-")),
            "{left:?}"
        );
        assert!(left.contains(&".vw-keep.tmp".to_string()));
    }
}

#[cfg(windows)]
mod windows {
    use super::super::{CheckedRoot, write_after_check};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Fixture {
        base: PathBuf,
        root: PathBuf,
        outside: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let base = std::env::temp_dir().join(format!(
                "vw-revert-win-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let root = base.join("root");
            let outside = base.join("outside");
            std::fs::create_dir_all(root.join("dir")).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(root.join("dir/file"), "inside").unwrap();
            std::fs::write(outside.join("file"), "outside").unwrap();
            Self {
                base,
                root,
                outside,
            }
        }
        fn checked_root(&self) -> CheckedRoot {
            let file = vw_platform::final_path::open_metadata(&self.root).unwrap();
            let (identity, _) = vw_platform::final_path::identity(&file).unwrap();
            CheckedRoot::open(&self.root, identity.components()).unwrap()
        }
        fn git_state(&self) -> (Vec<u8>, Vec<u8>) {
            let git = |args: &[&str]| {
                assert!(
                    std::process::Command::new("git")
                        .arg("-C")
                        .arg(&self.root)
                        .args(args)
                        .status()
                        .unwrap()
                        .success()
                );
            };
            git(&["init", "-q"]);
            git(&["config", "user.name", "Test"]);
            git(&["config", "user.email", "test@example.invalid"]);
            git(&["add", "dir/file"]);
            git(&["commit", "-qm", "init"]);
            (
                std::fs::read(self.root.join(".git/HEAD")).unwrap(),
                std::fs::read(self.root.join(".git/index")).unwrap(),
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn absolute_file_and_folder_links_are_created_under_the_open_parent() {
        let f = Fixture::new();
        let (head, index) = f.git_state();
        let root = f.checked_root();
        let (dir, _) = super::super::parent(&root, b"dir/file", false).unwrap();
        let file_target = f.outside.join("file");
        let test = "files::race_tests::windows::absolute_file_and_folder_links_are_created_under_the_open_parent";
        if !crate::files::link_preflight::test_link_created(
            vw_platform::fs_no_replace::create_link(
                &dir,
                std::ffi::OsStr::new("file-link"),
                &file_target,
                false,
            )
            .map(|_| ()),
            test,
        ) || !crate::files::link_preflight::test_link_created(
            vw_platform::fs_no_replace::create_link(
                &dir,
                std::ffi::OsStr::new("folder-link"),
                &f.outside,
                true,
            )
            .map(|_| ()),
            test,
        ) {
            return;
        }
        assert_eq!(
            std::fs::read(f.root.join("dir/file-link")).unwrap(),
            b"outside"
        );
        assert!(
            vw_platform::fs_no_replace::rename(
                &dir,
                std::ffi::OsStr::new("file-link"),
                std::ffi::OsStr::new("file")
            )
            .is_err()
        );
        vw_platform::fs_no_replace::rename(
            &dir,
            std::ffi::OsStr::new("file-link"),
            std::ffi::OsStr::new("file-moved"),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(f.root.join("dir/file-moved")).unwrap(),
            b"outside"
        );
        vw_platform::fs_no_replace::rename(
            &dir,
            std::ffi::OsStr::new("folder-link"),
            std::ffi::OsStr::new("folder-moved"),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(f.root.join("dir/folder-moved/file")).unwrap(),
            b"outside"
        );
        assert_eq!(std::fs::read(f.root.join("dir/file")).unwrap(), b"inside");
        std::fs::remove_file(f.root.join("dir/file-moved")).unwrap();
        std::fs::remove_dir(f.root.join("dir/folder-moved")).unwrap();
        assert_eq!(std::fs::read(f.root.join(".git/HEAD")).unwrap(), head);
        assert_eq!(std::fs::read(f.root.join(".git/index")).unwrap(), index);
    }

    #[test]
    fn failed_link_write_cleanup_names_the_retained_temporary_entry() {
        let f = Fixture::new();
        let (head, index) = f.git_state();
        let root = f.checked_root();
        let target = f.outside.join("file").to_string_lossy().replace('\\', "/");
        crate::files::LINK_CLEANUP_FAIL.with(|flag| flag.set(true));
        let result = write_after_check(
            &root,
            b"dir/file",
            target.as_bytes(),
            "120000",
            false,
            || {},
        );
        crate::files::LINK_CLEANUP_FAIL.with(|flag| flag.set(false));
        if let Err(ref error) = result
            && crate::files::link_preflight::link_privilege_missing(
                error,
                "files::race_tests::windows::failed_link_write_cleanup_names_the_retained_temporary_entry",
            )
        {
            return;
        }
        let left: Vec<_> = std::fs::read_dir(f.root.join("dir"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().starts_with(".vw-revert-"))
            .collect();
        assert_eq!(left.len(), 1);
        let name = left[0].to_string_lossy();
        assert_eq!(
            result.unwrap_err().to_string(),
            format!(
                "Revert stopped: Vibe Work could not remove its own temporary file {name} in {}. Some files may already have been changed. Delete that file, then open Changes again to see what remains.",
                f.root.join("dir").display()
            )
        );
        assert_eq!(std::fs::read(f.root.join("dir/file")).unwrap(), b"inside");
        assert_eq!(std::fs::read(f.outside.join("file")).unwrap(), b"outside");
        std::fs::remove_file(f.root.join("dir").join(&left[0])).unwrap();
        assert_eq!(std::fs::read(f.root.join(".git/HEAD")).unwrap(), head);
        assert_eq!(std::fs::read(f.root.join(".git/index")).unwrap(), index);
    }
}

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
        assert!(
            !left.iter().any(|n| n.starts_with(".vw-revert-")),
            "temporary file left behind: {left:?}"
        );

        // Control: restoring an absent deleted file still succeeds, and reverting a modified file still replaces.
        assert!(std::fs::remove_file(repo.join("notes.txt")).is_ok());
        assert!(std::fs::write(repo.join("mod.txt"), b"edited\n").is_ok());
        assert!(revert_blob(&baseline, "notes.txt", &[]).is_ok());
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
        let left: Vec<String> = std::fs::read_dir(&repo)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !left.iter().any(|n| n.starts_with(".vw-revert-")),
            "temporary file left behind: {left:?}"
        );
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
        let unplaced: Vec<_> = std::fs::read_dir(&repo)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with(".vw-revert-") && !name.starts_with(".vw-revert-hold-")
            })
            .collect();
        assert!(unplaced.is_empty(), "unplaced baseline tmp must be removed");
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

#[path = "files_post_verify_tests.rs"]
mod post_verify_tests;
