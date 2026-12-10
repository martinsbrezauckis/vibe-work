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
    fn failed_replacement_keeps_its_temporary_file_and_the_persons() {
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
        // Revert never removes a temporary entry on a failure path: its own stays, so does the person's.
        assert_eq!(
            left.iter().filter(|n| n.starts_with(".vw-revert-")).count(),
            1,
            "{left:?}"
        );
        assert!(left.contains(&".vw-keep.tmp".to_string()));
    }

    #[test]
    fn failure_after_the_exclusive_create_keeps_the_temporary_file() {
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
        assert_eq!(
            left.iter().filter(|n| n.starts_with(".vw-revert-")).count(),
            1,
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

include!("files_no_replace_tests.rs");

#[path = "files_post_verify_tests.rs"]
mod post_verify_tests;
