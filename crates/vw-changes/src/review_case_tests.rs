//! Reverting on case-insensitive file systems, and the checks made at action time.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Target, revert_hooked, revert_with_case};
use crate::{Baseline, ChangesError, SessionDir};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    base: PathBuf,
    repo: PathBuf,
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// A test that cannot run here says so on stdout (shown with `--nocapture` or `--show-output`): a skip must
/// never read as a plain ok.
fn skipped(reason: &str) {
    println!("SKIPPED {reason}");
}

impl Fixture {
    /// A repository whose first commit holds `files`, and the baseline taken right after.
    fn new(files: &[(&str, &str)]) -> (Self, Baseline) {
        Self::new_with(files, |_| {})
    }

    /// Like `new`, with `prepare` run on the repository before the first commit (it may add more files).
    fn new_with(files: &[(&str, &str)], prepare: impl FnOnce(&Path)) -> (Self, Baseline) {
        let base = std::env::temp_dir().join(format!(
            "vw-case-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.name", "Example"]);
        git(&repo, &["config", "user.email", "example@example.test"]);
        for (name, text) in files {
            if let Some(folder) = std::path::Path::new(name).parent() {
                std::fs::create_dir_all(repo.join(folder)).unwrap();
            }
            std::fs::write(repo.join(name), text).unwrap();
            git(&repo, &["add", name]);
        }
        prepare(&repo);
        git(&repo, &["commit", "-qm", "Start"]);
        let data = base.join("data");
        crate::prepare_root(&data).unwrap();
        let baseline = Baseline::take(
            crate::discover(&repo).unwrap().unwrap(),
            SessionDir::open(&data, "s").unwrap(),
        )
        .unwrap();
        (Self { base, repo }, baseline)
    }
    fn text(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.repo.join(name)).ok()
    }
    /// Names in the repository folder, as on disk.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.repo)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != ".git")
            .collect();
        names.sort();
        names
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn revert_all(baseline: &Baseline, named: &[&str]) -> Result<crate::Diff, ChangesError> {
    let fingerprint = crate::refresh(baseline).unwrap().fingerprint;
    revert_with_case(
        baseline,
        &Target::All { fingerprint },
        &named.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(),
        true,
    )
}

fn revert_file(
    baseline: &Baseline,
    path: &str,
    named: &[&str],
) -> Result<crate::Diff, ChangesError> {
    let blob = crate::refresh(baseline)
        .unwrap()
        .file(path)
        .unwrap()
        .blob
        .clone();
    revert_with_case(
        baseline,
        &Target::File {
            path: path.to_owned(),
            blob,
        },
        &named.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>(),
        true,
    )
}

#[test]
fn revert_all_does_not_restore_over_an_ignored_case_variant() {
    let (f, baseline) = Fixture::new(&[("Readme.md", "v1\n")]);
    std::fs::remove_file(f.repo.join("Readme.md")).unwrap();
    std::fs::write(f.repo.join("README.md"), "new user work\n").unwrap();
    std::fs::write(f.repo.join(".git/info/exclude"), "README.md\n").unwrap();
    let result = revert_all(&baseline, &[]);
    assert!(result.is_err(), "a differently-cased file is in the way");
    assert_eq!(f.text("README.md").as_deref(), Some("new user work\n"));
    assert_eq!(f.names().len(), 1, "nothing was written: {:?}", f.names());
}

#[test]
fn revert_all_does_not_restore_over_a_staged_case_variant() {
    let (f, baseline) = Fixture::new(&[("Readme.md", "v1\n")]);
    std::fs::remove_file(f.repo.join("Readme.md")).unwrap();
    std::fs::write(f.repo.join("README.md"), "new user work\n").unwrap();
    git(&f.repo, &["add", "README.md"]);
    let result = revert_all(&baseline, &[]);
    assert!(result.is_err(), "a differently-cased file is in the way");
    assert_eq!(f.text("README.md").as_deref(), Some("new user work\n"));
    assert_eq!(f.names().len(), 1, "nothing was written: {:?}", f.names());
}

#[test]
fn reverting_a_deleted_file_does_not_overwrite_a_case_variant() {
    let (f, baseline) = Fixture::new(&[("Readme.md", "v1\n")]);
    std::fs::remove_file(f.repo.join("Readme.md")).unwrap();
    std::fs::write(f.repo.join("README.md"), "v2\n").unwrap();
    let result = revert_file(&baseline, "Readme.md", &[]);
    assert!(result.is_err(), "a differently-cased file is in the way");
    assert_eq!(f.text("README.md").as_deref(), Some("v2\n"));
    assert_eq!(f.names().len(), 1, "nothing was written: {:?}", f.names());
}

#[test]
fn reverting_a_rename_does_not_overwrite_a_case_variant_of_the_old_name() {
    let (f, baseline) = Fixture::new(&[("Foo.txt", "same\n")]);
    std::fs::rename(f.repo.join("Foo.txt"), f.repo.join("Bar.txt")).unwrap();
    std::fs::write(f.repo.join("foo.txt"), "v2\n").unwrap();
    let result = revert_file(&baseline, "Bar.txt", &["Bar.txt"]);
    assert!(result.is_err(), "a differently-cased file is in the way");
    assert_eq!(f.text("foo.txt").as_deref(), Some("v2\n"));
    assert_eq!(f.text("Bar.txt").as_deref(), Some("same\n"));
}

#[test]
fn reverting_a_deleted_file_still_works_without_a_case_variant() {
    let (f, baseline) = Fixture::new(&[("Readme.md", "v1\n"), ("other.txt", "x\n")]);
    std::fs::remove_file(f.repo.join("Readme.md")).unwrap();
    revert_file(&baseline, "Readme.md", &[]).unwrap();
    assert_eq!(f.text("Readme.md").as_deref(), Some("v1\n"));
}

#[cfg(unix)]
#[test]
fn a_case_twin_that_is_a_different_folder_is_not_case_insensitive() {
    let (f, _baseline) = Fixture::new(&[("a", "a\n")]);
    // A real second folder: only possible where names are case-sensitive.
    if std::fs::create_dir(f.repo.join(".GIT")).is_ok() {
        assert!(!crate::worktree::case_insensitive(&f.repo));
    }
}

#[cfg(unix)]
#[test]
fn a_case_twin_that_is_the_same_folder_is_case_insensitive() {
    let (f, _baseline) = Fixture::new(&[("a", "a\n")]);
    let _ = std::os::unix::fs::symlink(".git", f.repo.join(".GIT"));
    assert!(crate::worktree::case_insensitive(&f.repo));
}

/// Where only part of the tree compares without case, `case_insensitive(root)` is false: the identity check
/// still refuses to delete what the restore just wrote.
#[cfg(target_os = "macos")]
#[test]
fn a_case_alias_is_refused_by_identity_without_a_second_link() {
    let (f, baseline) = Fixture::new(&[("Readme", "before\n")]);
    std::fs::rename(f.repo.join("Readme"), f.repo.join("README")).unwrap();
    std::fs::write(f.repo.join("README"), "changed\n").unwrap();
    let fingerprint = crate::refresh(&baseline).unwrap().fingerprint;
    let result = revert_with_case(
        &baseline,
        &Target::All { fingerprint },
        &["README".into()],
        false,
    );
    assert!(result.is_err());
    assert_eq!(f.text("README").as_deref(), Some("changed\n"));
}

#[cfg(unix)]
#[test]
fn a_staged_file_renamed_only_in_case_counts_as_tracked() {
    let (f, baseline) = Fixture::new(&[("a", "a\n")]);
    let _ = std::os::unix::fs::symlink(".git", f.repo.join(".GIT"));
    std::fs::write(f.repo.join("Notes.md"), "draft\n").unwrap();
    git(&f.repo, &["add", "Notes.md"]);
    std::fs::rename(f.repo.join("Notes.md"), f.repo.join("notes.md")).unwrap();
    let diff = crate::refresh(&baseline).unwrap();
    let file = diff.file("notes.md").unwrap();
    assert_eq!(file.tracked_now, Some(true));
    assert!(file.kept_on_revert);
}

#[test]
fn a_large_file_that_changed_since_it_was_shown_is_stale() {
    for change in ["grow", "touch"] {
        let (f, baseline) = Fixture::new(&[("a", "a\n")]);
        let big = f.repo.join("big.bin");
        let size = crate::LARGE_UNTRACKED + 1024;
        std::fs::File::create(&big).unwrap().set_len(size).unwrap();
        let shown = crate::refresh(&baseline).unwrap();
        let file = shown.file("big.bin").unwrap();
        assert_eq!(file.content, crate::ContentKind::LargeUntracked);
        let target = Target::File {
            path: "big.bin".into(),
            blob: file.blob.clone(),
        };
        let file = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
        if change == "grow" {
            file.set_len(size + 4096).unwrap();
        } else {
            file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
                .unwrap();
        }
        drop(file);
        assert_ne!(
            crate::refresh(&baseline).unwrap().fingerprint,
            shown.fingerprint,
            "{change}: the fingerprint covers the version"
        );
        let result = revert_with_case(&baseline, &target, &["big.bin".into()], false);
        assert!(
            matches!(result, Err(ChangesError::Stale { .. })),
            "{change}: {result:?}"
        );
        assert!(big.exists(), "{change}");
    }
}

#[cfg(unix)]
#[test]
fn a_checkout_swapped_while_the_diff_is_made_is_not_written() {
    let (f, baseline) = Fixture::new(&[("Readme", "before\n")]);
    std::fs::write(f.repo.join("Readme"), "changed\n").unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("Readme")
        .unwrap()
        .blob
        .clone();
    let moved = f.base.join("moved");
    let result = revert_hooked(
        &baseline,
        &Target::File {
            path: "Readme".into(),
            blob,
        },
        &[],
        false,
        || {
            // The decoy is a full copy, so the rest of the action would work on it without complaint.
            std::fs::rename(&f.repo, &moved).unwrap();
            let copied = Command::new("cp")
                .arg("-a")
                .arg(&moved)
                .arg(&f.repo)
                .status()
                .unwrap();
            assert!(copied.success());
        },
    );
    assert!(result.is_err());
    assert_eq!(
        std::fs::read_to_string(moved.join("Readme")).unwrap(),
        "changed\n"
    );
}

#[test]
fn a_file_edited_while_the_diff_is_made_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("Readme", "before\n")]);
    std::fs::write(f.repo.join("Readme"), "changed\n").unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("Readme")
        .unwrap()
        .blob
        .clone();
    let result = revert_hooked(
        &baseline,
        &Target::File {
            path: "Readme".into(),
            blob,
        },
        &[],
        false,
        || std::fs::write(f.repo.join("Readme"), "newest edit\n").unwrap(),
    );
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(f.text("Readme").as_deref(), Some("newest edit\n"));
}

/// What `revert` does: the case rules are read from the real root.
fn revert_real_file(baseline: &Baseline, path: &str) -> Result<crate::Diff, ChangesError> {
    let blob = crate::refresh(baseline)
        .unwrap()
        .file(path)
        .unwrap()
        .blob
        .clone();
    super::revert(
        baseline,
        &Target::File {
            path: path.to_owned(),
            blob,
        },
        &[],
    )
}

#[test]
fn a_staged_new_spelling_after_git_rm_cached_is_never_overwritten() {
    let (f, baseline) = Fixture::new(&[("Readme.md", "v1\n")]);
    if !crate::worktree::case_insensitive(&f.repo) {
        skipped("two spellings are two files on this file system: nothing can be overwritten");
        return;
    }
    std::fs::remove_file(f.repo.join("Readme.md")).unwrap();
    std::fs::write(f.repo.join("README.md"), "v2\n").unwrap();
    git(&f.repo, &["rm", "-q", "--cached", "Readme.md"]);
    git(&f.repo, &["add", "README.md"]);
    let result = revert_real_file(&baseline, "Readme.md");
    assert!(result.is_err(), "{result:?}");
    assert_eq!(f.text("README.md").as_deref(), Some("v2\n"));
    assert_eq!(f.names().len(), 1, "{:?}", f.names());
}

/// The person's file is spelled in the other Unicode normal form (git precomposes names; APFS treats the
/// two forms as one name): restoring the precomposed name would replace it. No case folding is involved.
#[cfg(target_os = "macos")]
#[test]
fn a_differently_normalised_twin_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("Caf\u{e9}.md", "v1\n")]);
    std::fs::remove_file(f.repo.join("Caf\u{e9}.md")).unwrap();
    std::fs::write(f.repo.join("Cafe\u{301}.md"), "v2\n").unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("Caf\u{e9}.md")
        .unwrap()
        .blob
        .clone();
    let result = revert_with_case(
        &baseline,
        &Target::File {
            path: "Caf\u{e9}.md".into(),
            blob,
        },
        &[],
        false,
    );
    assert!(result.is_err(), "{result:?}");
    assert_eq!(f.text("Cafe\u{301}.md").as_deref(), Some("v2\n"));
}

/// A folder under a case-sensitive root that compares without case (`chattr +F` on ext4 with the casefold
/// feature). Skipped, loudly, where the file system cannot do that.
#[cfg(target_os = "linux")]
#[test]
fn a_casefold_folder_twin_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("assets/Readme.md", "v1\n")]);
    std::fs::remove_dir_all(f.repo.join("assets")).unwrap();
    std::fs::create_dir(f.repo.join("assets")).unwrap();
    let set = Command::new("chattr")
        .arg("+F")
        .arg(f.repo.join("assets"))
        .output();
    if !set.is_ok_and(|out| out.status.success()) {
        skipped("this file system has no casefold directories (chattr +F failed)");
        return;
    }
    std::fs::write(f.repo.join("assets/README.md"), "v2\n").unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("assets/Readme.md")
        .unwrap()
        .blob
        .clone();
    let result = revert_with_case(
        &baseline,
        &Target::File {
            path: "assets/Readme.md".into(),
            blob,
        },
        &[],
        false,
    );
    assert!(result.is_err(), "{result:?}");
    assert_eq!(f.text("assets/README.md").as_deref(), Some("v2\n"));
}

#[test]
fn a_file_that_appears_under_the_exact_name_before_the_snapshot_is_not_overwritten() {
    for insensitive in [false, true] {
        let (f, baseline) = Fixture::new(&[("Readme", "before\n")]);
        std::fs::remove_file(f.repo.join("Readme")).unwrap();
        let blob = crate::refresh(&baseline)
            .unwrap()
            .file("Readme")
            .unwrap()
            .blob
            .clone();
        let result = revert_hooked(
            &baseline,
            &Target::File {
                path: "Readme".into(),
                blob,
            },
            &[],
            insensitive,
            || std::fs::write(f.repo.join("Readme"), "newest edit\n").unwrap(),
        );
        assert!(result.is_err(), "{insensitive}: {result:?}");
        assert_eq!(f.text("Readme").as_deref(), Some("newest edit\n"));
    }
}

/// A writer that keeps the old modification time (rsync -t, a sync client) and the length.
#[test]
fn an_edit_that_keeps_length_and_mtime_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("Readme", "before\n")]);
    std::fs::write(f.repo.join("Readme"), "changed\n").unwrap();
    let old_time = std::fs::metadata(f.repo.join("Readme"))
        .unwrap()
        .modified()
        .unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("Readme")
        .unwrap()
        .blob
        .clone();
    let result = revert_hooked(
        &baseline,
        &Target::File {
            path: "Readme".into(),
            blob,
        },
        &[],
        false,
        || {
            std::fs::write(f.repo.join("Readme"), "chang3d\n").unwrap();
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(f.repo.join("Readme"))
                .unwrap();
            file.set_modified(old_time).unwrap();
        },
    );
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(f.text("Readme").as_deref(), Some("chang3d\n"));
}

#[test]
fn the_same_edit_is_not_deleted_either() {
    let (f, baseline) = Fixture::new(&[("a", "a\n")]);
    std::fs::write(f.repo.join("New"), "mine\n").unwrap();
    let old_time = std::fs::metadata(f.repo.join("New"))
        .unwrap()
        .modified()
        .unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("New")
        .unwrap()
        .blob
        .clone();
    let result = revert_hooked(
        &baseline,
        &Target::File {
            path: "New".into(),
            blob,
        },
        &["New".into()],
        false,
        || {
            std::fs::write(f.repo.join("New"), "m1ne\n").unwrap();
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(f.repo.join("New"))
                .unwrap();
            file.set_modified(old_time).unwrap();
        },
    );
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(f.text("New").as_deref(), Some("m1ne\n"));
}

/// `.git` opens but `.GIT` cannot be decided: the refusal checks assume names compare without case.
#[cfg(unix)]
#[test]
fn an_undecidable_upper_case_git_counts_as_case_insensitive_for_refusals() {
    use std::os::unix::fs::PermissionsExt;
    let (f, _baseline) = Fixture::new(&[("a", "a\n")]);
    let locked = f.base.join("locked");
    std::fs::create_dir(&locked).unwrap();
    if std::os::unix::fs::symlink(&locked, f.repo.join(".GIT")).is_err() {
        skipped("`.GIT` already is `.git`: a case-insensitive root, nothing to decide");
        return;
    }
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let undecidable = std::fs::File::open(f.repo.join(".GIT"))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    let strict = crate::worktree::case_insensitive_or_unknown(&f.repo);
    let plain = crate::worktree::case_insensitive(&f.repo);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !undecidable {
        skipped("permissions are not enforced here (running as root?)");
        return;
    }
    assert!(strict, "refusals must assume insensitive");
    assert!(!plain, "case-only rename detection must not");
}

/// An ordinary revert of a Modified file must not come back Stale because the re-read hashes differently
/// from the scan: CRLF working text under core.autocrlf=true.
#[test]
fn an_ordinary_revert_of_a_crlf_file_under_autocrlf_succeeds() {
    let (f, baseline) = Fixture::new(&[("Readme", "one\ntwo\n")]);
    git(&f.repo, &["config", "core.autocrlf", "true"]);
    std::fs::write(f.repo.join("Readme"), "one\r\nchanged\r\n").unwrap();
    let result = revert_file(&baseline, "Readme", &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(f.text("Readme").as_deref(), Some("one\ntwo\n"));
}

/// The same for a symlink that was retargeted.
#[cfg(unix)]
#[test]
fn an_ordinary_revert_of_a_retargeted_symlink_succeeds() {
    let (f, baseline) = Fixture::new_with(&[("a", "a\n"), ("b", "b\n")], |repo| {
        std::os::unix::fs::symlink("a", repo.join("link")).unwrap();
        git(repo, &["add", "link"]);
    });
    std::fs::remove_file(f.repo.join("link")).unwrap();
    std::os::unix::fs::symlink("b", f.repo.join("link")).unwrap();
    let result = revert_file(&baseline, "link", &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        std::fs::read_link(f.repo.join("link")).unwrap(),
        std::path::Path::new("a")
    );
}

/// A file arrives under the exact name of a deleted one by `mv`, `cp -p` or a sync client: it keeps an OLD
/// modification time, so only the exact-name rule can see it. Runs on any file system.
#[test]
fn a_file_that_arrives_with_an_old_mtime_under_a_deleted_name_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("Readme", "before\n")]);
    std::fs::remove_file(f.repo.join("Readme")).unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("Readme")
        .unwrap()
        .blob
        .clone();
    let result = revert_hooked(
        &baseline,
        &Target::File {
            path: "Readme".into(),
            blob,
        },
        &[],
        false,
        || {
            std::fs::write(f.repo.join("Readme"), "arrived\n").unwrap();
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(f.repo.join("Readme"))
                .unwrap();
            file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
                .unwrap();
        },
    );
    assert!(result.is_err(), "{result:?}");
    assert_eq!(f.text("Readme").as_deref(), Some("arrived\n"));
}

/// A changed binary file that keeps its size and modification time (up to the 8 MiB re-read limit).
#[test]
fn a_binary_edit_that_keeps_length_and_mtime_is_not_overwritten() {
    let (f, baseline) = Fixture::new(&[("data.bin", "\0base")]);
    std::fs::write(f.repo.join("data.bin"), b"\0one!!").unwrap();
    let old_time = std::fs::metadata(f.repo.join("data.bin"))
        .unwrap()
        .modified()
        .unwrap();
    let blob = crate::refresh(&baseline)
        .unwrap()
        .file("data.bin")
        .unwrap()
        .blob
        .clone();
    let result = revert_hooked(
        &baseline,
        &Target::File {
            path: "data.bin".into(),
            blob,
        },
        &[],
        false,
        || {
            std::fs::write(f.repo.join("data.bin"), b"\0two!!").unwrap();
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(f.repo.join("data.bin"))
                .unwrap();
            file.set_modified(old_time).unwrap();
        },
    );
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(std::fs::read(f.repo.join("data.bin")).unwrap(), b"\0two!!");
}

/// `.git` itself cannot be identified (not "missing"): the rules are unknown, so refusals assume the worst.
#[cfg(unix)]
#[test]
fn an_unreadable_dot_git_is_unknown_not_case_sensitive() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!(
        "vw-dotgit-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::set_permissions(root.join(".git"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let undecidable = std::fs::File::open(root.join(".git"))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    let unknown = crate::worktree::case_insensitive_or_unknown(&root);
    let strict = crate::worktree::case_insensitive(&root);
    std::fs::set_permissions(root.join(".git"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    if !undecidable {
        skipped("permissions are not enforced here (running as root?)");
        return;
    }
    assert!(unknown, "an unidentifiable .git must count as unknown");
    assert!(!strict, "case-only rename detection must stay strict");
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_case_rename_does_not_overwrite_an_edit_after_renaming_back() {
    let (f, baseline) = Fixture::new(&[("Readme", "before\n")]);
    if !crate::worktree::case_insensitive(&f.repo) {
        println!("SKIPPED case-sensitive file system");
        return;
    }
    std::fs::rename(f.repo.join("Readme"), f.repo.join("README")).unwrap();
    let new_path = f.repo.join("Readme");
    super::AFTER_CASE_RENAME.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            std::fs::write(new_path, "person's new work\n").unwrap();
        }));
    });
    let result = revert_file(&baseline, "README", &[]);
    assert!(
        result.is_ok() || matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(f.text("Readme").as_deref(), Some("person's new work\n"));
}

#[cfg(windows)]
#[test]
fn revert_all_with_a_symlink_keeps_an_ordinary_edit_when_refused() {
    let (f, baseline) = Fixture::new(&[("a.txt", "base\n")]);
    std::fs::write(f.repo.join("a.txt"), "edited\n").unwrap();
    if let Err(error) = std::os::windows::fs::symlink_file("a.txt", f.repo.join("z-link")) {
        println!("SKIPPED Windows symlink creation: {error}");
        return;
    }
    let diff = crate::refresh(&baseline).unwrap();
    assert!(diff.file("a.txt").is_some());
    assert!(diff.file("z-link").is_some());
    let result = revert_all(&baseline, &["z-link"]);
    assert!(
        matches!(&result, Err(ChangesError::Refused(why)) if why == "z-link: symbolic links cannot be reverted on Windows yet. Nothing was changed; revert the other files one at a time."),
        "{result:?}"
    );
    assert_eq!(f.text("a.txt").as_deref(), Some("edited\n"));
    assert!(std::fs::symlink_metadata(f.repo.join("z-link")).is_ok());
}

#[cfg(windows)]
#[test]
fn a_single_symlink_is_refused_and_an_ordinary_row_can_still_revert() {
    let (f, baseline) = Fixture::new(&[("a.txt", "base\n")]);
    std::fs::write(f.repo.join("a.txt"), "edited\n").unwrap();
    if let Err(error) = std::os::windows::fs::symlink_file("a.txt", f.repo.join("z-link")) {
        println!("SKIPPED Windows symlink creation: {error}");
        return;
    }
    let result = revert_file(&baseline, "z-link", &["z-link"]);
    assert!(
        matches!(&result, Err(ChangesError::Refused(why)) if why == "z-link: symbolic links cannot be reverted on Windows yet. Nothing was changed; revert the other files one at a time."),
        "{result:?}"
    );
    assert_eq!(f.text("a.txt").as_deref(), Some("edited\n"));
    assert!(std::fs::symlink_metadata(f.repo.join("z-link")).is_ok());
    revert_file(&baseline, "a.txt", &[]).unwrap();
    assert_eq!(f.text("a.txt").as_deref(), Some("base\n"));
    assert!(std::fs::symlink_metadata(f.repo.join("z-link")).is_ok());
}

#[cfg(windows)]
#[test]
fn a_deleted_baseline_symlink_is_restored_as_a_link() {
    let created = std::cell::Cell::new(false);
    let (f, baseline) = Fixture::new_with(&[("a.txt", "base\n")], |repo| {
        git(repo, &["config", "core.symlinks", "true"]);
        match std::os::windows::fs::symlink_file("a.txt", repo.join("z-link")) {
            Ok(()) => {
                created.set(true);
                git(repo, &["add", "z-link"]);
            }
            Err(error) => println!("SKIPPED Windows symlink creation: {error}"),
        }
    });
    if !created.get() {
        return;
    }
    let target = std::fs::read_link(f.repo.join("z-link")).unwrap();
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let head = Command::new("git")
        .arg("-C")
        .arg(&f.repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap()
        .stdout;
    std::fs::remove_file(f.repo.join("z-link")).unwrap();
    let result = revert_file(&baseline, "z-link", &[]);
    assert!(result.is_ok(), "{result:?}");
    assert!(
        std::fs::symlink_metadata(f.repo.join("z-link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_link(f.repo.join("z-link")).unwrap(), target);
    assert_eq!(std::fs::read(f.repo.join("a.txt")).unwrap(), b"base\n");
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
    assert_eq!(
        Command::new("git")
            .arg("-C")
            .arg(&f.repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
        head
    );
}
