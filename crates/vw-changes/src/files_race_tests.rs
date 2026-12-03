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
        let _ = write_after_check(&root, b"dir/file", b"replacement", "100644", || f.swap());
        assert_eq!(std::fs::read(f.outside.join("file")).unwrap(), b"outside");
    }

    #[test]
    fn failed_replacement_removes_only_its_own_temporary_file() {
        let f = Fixture::new();
        let root = f.checked_root();
        std::fs::write(f.root.join("dir/.vw-keep.tmp"), "the person's").unwrap();
        // A folder appears at the leaf after the check, so the final rename fails.
        let result = write_after_check(&root, b"dir/file", b"replacement", "100644", || {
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
        let result = write_after_check(&root, b"dir/file", b"replacement", "100644", || {});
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
