//! Follow-up Revert tests for large untracked content checks, checkout identity, and partial interruptions.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use super::{Target, revert_hooked};
use crate::{Baseline, ChangesError, ContentKind, Diff, SessionDir};

static NEXT: AtomicU64 = AtomicU64::new(0);
const NOTES: &[u8] = b"kept in git\n";
const PARTIAL_MSG: &str = "Revert stopped after changing some files. The other files were not changed. Open Changes again to see what remains.";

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

fn git_bytes(repo: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    output.stdout
}

fn set_time(path: &Path, time: SystemTime) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

impl Fixture {
    fn new(files: &[(&str, &[u8])], aged: &[&str]) -> (Self, Baseline) {
        let base = std::env::temp_dir().join(format!(
            "vw-followup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.name", "Example"]);
        git(&repo, &["config", "user.email", "example@example.test"]);
        for (name, bytes) in files {
            if let Some(folder) = Path::new(name).parent() {
                std::fs::create_dir_all(repo.join(folder)).unwrap();
            }
            std::fs::write(repo.join(name), bytes).unwrap();
            git(&repo, &["add", name]);
        }
        git(&repo, &["commit", "-qm", "Start"]);
        let ago = SystemTime::now() - Duration::from_secs(3600);
        for name in aged {
            set_time(&repo.join(name), ago);
        }
        let data = base.join("data");
        crate::prepare_root(&data).unwrap();
        let baseline = Baseline::take(
            crate::discover(&repo).unwrap().unwrap(),
            SessionDir::open(&data, "s").unwrap(),
        )
        .unwrap();
        (Self { base, repo }, baseline)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn names(named: &[&str]) -> Vec<String> {
    named.iter().map(|n| (*n).to_owned()).collect()
}

fn revert_all(
    baseline: &Baseline,
    named: &[&str],
    hook: impl FnOnce(),
) -> Result<Diff, ChangesError> {
    let fingerprint = crate::refresh(baseline).unwrap().fingerprint;
    revert_hooked(
        baseline,
        &Target::All { fingerprint },
        &names(named),
        false,
        hook,
    )
}

fn revert_row(
    baseline: &Baseline,
    path: &str,
    named: &[&str],
    hook: impl FnOnce(),
) -> Result<Diff, ChangesError> {
    let blob = crate::refresh(baseline)
        .unwrap()
        .file(path)
        .unwrap()
        .blob
        .clone();
    revert_hooked(
        baseline,
        &Target::File {
            path: path.to_owned(),
            blob,
        },
        &names(named),
        false,
        hook,
    )
}

fn row(baseline: &Baseline, path: &str) -> crate::FileChange {
    crate::refresh(baseline)
        .unwrap()
        .file(path)
        .unwrap_or_else(|| panic!("{path} is not listed"))
        .clone()
}

fn q1_confirm(baseline: &Baseline, target: &Target) -> (crate::RevertConfirmation, Vec<String>) {
    let prepared = crate::prepare_revert(baseline, target).unwrap();
    let deletes = prepared.delete_paths().iter().cloned().collect();
    (prepared, deletes)
}

fn q1_fixture() -> (Fixture, Baseline, Target, PathBuf) {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    let path = f.repo.join("new.bin");
    let file = std::fs::File::create(&path).unwrap();
    file.set_len(21 << 20).unwrap();
    let target = Target::All {
        fingerprint: crate::refresh(&baseline).unwrap().fingerprint,
    };
    (f, baseline, target, path)
}

fn rewrite_q1(path: &Path) {
    use std::io::Write as _;
    let stamp = path.metadata().unwrap().modified().unwrap();
    let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.write_all(&[1]).unwrap();
    file.set_modified(stamp).unwrap();
}

#[test]
fn q1_rewrite_after_confirmation_leaves_every_file_unchanged() {
    let (f, baseline, _, path) = q1_fixture();
    let tracked = f.repo.join("tracked");
    let small = f.repo.join("another-new.txt");
    std::fs::write(&small, b"other bytes\n").unwrap();
    std::fs::write(
        &tracked, b"edited
",
    )
    .unwrap();
    let target = Target::All {
        fingerprint: crate::refresh(&baseline).unwrap().fingerprint,
    };
    let (prepared, deletes) = q1_confirm(&baseline, &target);
    rewrite_q1(&path);
    let result = crate::revert_confirmed(&baseline, &target, &deletes, prepared);
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap()[0], 1);
    assert_eq!(
        std::fs::read(tracked).unwrap(),
        b"edited
"
    );
}

#[test]
fn q1_unchanged_large_file_is_deleted() {
    let (_f, baseline, target, path) = q1_fixture();
    let (prepared, deletes) = q1_confirm(&baseline, &target);
    crate::revert_confirmed(&baseline, &target, &deletes, prepared).unwrap();
    assert!(!path.exists());
}

#[test]
fn q1_confirmation_binds_a_rewrite_before_confirmation() {
    let (_f, baseline, target, path) = q1_fixture();
    rewrite_q1(&path);
    let (prepared, deletes) = q1_confirm(&baseline, &target);
    crate::revert_confirmed(&baseline, &target, &deletes, prepared).unwrap();
    assert!(!path.exists());
}

#[test]
fn q1_named_large_file_without_a_confirmation_is_stale() {
    let (_f, baseline, target, path) = q1_fixture();
    assert!(matches!(
        crate::revert(&baseline, &target, &names(&["new.bin"])),
        Err(ChangesError::Stale { .. })
    ));
    assert!(path.exists());
}

#[test]
fn q1_over_bound_file_is_kept_with_notice() {
    let (_f, baseline, _, path) = q1_fixture();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(crate::objects::MAX_RESTORE_BLOB_BYTES as u64 + 1)
        .unwrap();
    let target = Target::All {
        fingerprint: crate::refresh(&baseline).unwrap().fingerprint,
    };
    let (prepared, deletes) = q1_confirm(&baseline, &target);
    assert!(
        deletes.is_empty(),
        "the hash bound must exclude the file from deletion: {deletes:?}"
    );
    assert_eq!(
        prepared.kept().get("new.bin").map(String::as_str),
        Some(
            "Revert kept new.bin because it is too large to check. Delete it yourself if you no longer need it."
        )
    );
    crate::revert_confirmed(&baseline, &target, &deletes, prepared).unwrap();
    assert_eq!(
        path.metadata().unwrap().len(),
        crate::objects::MAX_RESTORE_BLOB_BYTES as u64 + 1
    );
}

#[test]
fn large_untracked_content_requires_the_confirmed_digest() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    let path = f.repo.join("export.bin");
    let bytes = vec![1_u8; 21 << 20];
    std::fs::write(&path, &bytes).unwrap();
    let diff = crate::refresh(&baseline).unwrap();
    let mut row = diff.file("export.bin").unwrap().clone();
    assert_eq!(row.content, ContentKind::LargeUntracked);
    let root =
        crate::files::CheckedRoot::open(&baseline.repo().root, baseline.root_identity()).unwrap();
    let format = &baseline.repo().object_format;

    row.content_sha256 = Some(crate::files::sha256_bytes(&bytes));
    crate::files::verify_content(&root, format, &row).unwrap();

    let other = vec![2_u8; bytes.len()];
    std::fs::write(&path, &other).unwrap();
    assert!(matches!(
        crate::files::verify_content(&root, format, &row),
        Err(ChangesError::Stale { .. })
    ));
    assert_eq!(std::fs::read(path).unwrap(), other);

    row.content_sha256 = None;
    assert!(matches!(
        crate::files::verify_content(&root, format, &row),
        Err(ChangesError::Stale { .. })
    ));
}

#[test]
fn a_large_untracked_file_rewritten_with_the_same_stamp_is_kept() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    let path = f.repo.join("new.bin");
    let bytes = vec![1_u8; 21 << 20];
    std::fs::write(&path, &bytes).unwrap();
    let mut rewritten = bytes.clone();
    *rewritten.last_mut().unwrap() = 2;
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    let hook_path = path.clone();
    let body = rewritten.clone();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let target = Target::File {
        path: "new.bin".into(),
        blob: row(&baseline, "new.bin").blob,
    };
    let (prepared, deletes) = q1_confirm(&baseline, &target);
    let result = super::revert_inner(
        &baseline,
        &target,
        &deletes,
        false,
        Some(&prepared),
        move || {
            std::fs::write(&hook_path, &body).unwrap();
            set_time(&hook_path, time);
        },
    );
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), rewritten);
    assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn large_untracked_chat_output_can_still_be_reverted() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    let path = f.repo.join("export.bin");
    std::fs::write(&path, vec![1_u8; 21 << 20]).unwrap();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let target = Target::File {
        path: "export.bin".into(),
        blob: row(&baseline, "export.bin").blob,
    };
    let (prepared, deletes) = q1_confirm(&baseline, &target);
    crate::revert_confirmed(&baseline, &target, &deletes, prepared).unwrap();
    assert!(!path.exists());
    assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn revert_works_in_the_same_checkout_and_refuses_a_replacement_checkout() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &[]);
    let path = f.repo.join("notes.txt");
    std::fs::write(&path, b"edited in the original checkout\n").unwrap();
    revert_row(&baseline, "notes.txt", &[], || {}).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), NOTES);

    std::fs::write(&path, b"an edit before reopening this folder\n").unwrap();
    let target = Target::File {
        path: "notes.txt".into(),
        blob: row(&baseline, "notes.txt").blob,
    };
    let state_path = baseline.dir().path().join("state.json");
    let state = std::fs::read(&state_path).unwrap();
    std::fs::rename(f.repo.join(".git"), f.base.join("old-git")).unwrap();
    git(&f.repo, &["init", "-q"]);
    std::fs::write(&path, b"new checkout's working file\n").unwrap();

    let result = crate::revert(&baseline, &target, &[]);
    assert!(matches!(result, Err(ChangesError::BaselineLost(_))));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"new checkout's working file\n"
    );
    assert_eq!(std::fs::read(&state_path).unwrap(), state);
}

#[test]
#[cfg(unix)]
fn revert_all_reports_files_left_after_a_write_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;

    let (f, baseline) = Fixture::new(&[("a.txt", b"first\n"), ("locked/b.txt", b"second\n")], &[]);
    let first = f.repo.join("a.txt");
    let second = f.repo.join("locked/b.txt");
    std::fs::write(&first, b"edited first\n").unwrap();
    std::fs::write(&second, b"edited second\n").unwrap();
    let folder = second.parent().unwrap();
    let permissions = std::fs::metadata(folder).unwrap().permissions();
    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555)).unwrap();
    let result = revert_all(&baseline, &[], || {});
    std::fs::set_permissions(folder, permissions).unwrap();

    assert_eq!(std::fs::read(&first).unwrap(), b"first\n");
    assert_eq!(std::fs::read(&second).unwrap(), b"edited second\n");
    assert_eq!(result.unwrap_err().to_string(), PARTIAL_MSG);
    let remaining = crate::refresh(&baseline).unwrap();
    assert!(remaining.file("a.txt").is_none());
    assert!(remaining.file("locked/b.txt").is_some());

    let done = revert_all(&baseline, &[], || {}).unwrap();
    assert_eq!(done.files, []);
    assert_eq!(std::fs::read(&second).unwrap(), b"second\n");
}

#[test]
fn a_rename_edit_immediately_before_delete_is_kept_after_partial_revert() {
    let (f, baseline) = Fixture::new(&[("notes.txt", NOTES)], &["notes.txt"]);
    std::fs::rename(f.repo.join("notes.txt"), f.repo.join("moved.txt")).unwrap();
    let path = f.repo.join("moved.txt");
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    crate::files::AFTER_DELETE_CHECK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |full| {
            std::fs::write(full, b"person's edit\n").unwrap();
        }));
    });
    let result = revert_row(&baseline, "moved.txt", &["moved.txt"], || {});
    assert_eq!(result.unwrap_err().to_string(), PARTIAL_MSG);
    assert_eq!(std::fs::read(&path).unwrap(), b"person's edit\n");
    assert_eq!(std::fs::read(f.repo.join("notes.txt")).unwrap(), NOTES);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn a_new_file_added_to_git_while_held_is_not_deleted() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    std::fs::write(f.repo.join("new.txt"), b"new content\n").unwrap();
    let oid = String::from_utf8(git_bytes(&f.repo, &["hash-object", "-w", "new.txt"]))
        .unwrap()
        .trim()
        .to_owned();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let repo = f.repo.clone();
    crate::files::AFTER_HOLD_CHECK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_| {
            let entry = format!("100644,{oid},new.txt");
            git(&repo, &["update-index", "--add", "--cacheinfo", &entry]);
        }));
    });
    let result = revert_row(&baseline, "new.txt", &["new.txt"], || {});
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(
        std::fs::read(f.repo.join("new.txt")).unwrap(),
        b"new content\n"
    );
    assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
}

#[test]
fn a_new_file_ignored_while_held_is_not_deleted() {
    let (f, baseline) = Fixture::new(&[("tracked", NOTES)], &[]);
    std::fs::write(f.repo.join("new.txt"), b"new content\n").unwrap();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let repo = f.repo.clone();
    crate::files::AFTER_HOLD_CHECK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_| {
            std::fs::write(repo.join(".gitignore"), b"new.txt\n").unwrap();
        }));
    });
    let result = revert_row(&baseline, "new.txt", &["new.txt"], || {});
    assert!(
        matches!(result, Err(ChangesError::Stale { .. })),
        "{result:?}"
    );
    assert_eq!(
        std::fs::read(f.repo.join("new.txt")).unwrap(),
        b"new content\n"
    );
    assert_eq!(
        std::fs::read(f.repo.join(".gitignore")).unwrap(),
        b"new.txt\n"
    );
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
}

#[test]
fn a_hold_conflict_during_partial_revert_preserves_recovery_message() {
    let (f, baseline) = Fixture::new(
        &[("a.txt", b"first\n"), ("notes.txt", NOTES)],
        &["notes.txt"],
    );
    // Deleting a.txt restores it through write_no_replace (without firing AFTER_HOLD_CHECK).
    std::fs::remove_file(f.repo.join("a.txt")).unwrap();
    std::fs::rename(f.repo.join("notes.txt"), f.repo.join("moved.txt")).unwrap();
    let moved_path = f.repo.join("moved.txt");
    crate::files::AFTER_HOLD_CHECK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |full| {
            let folder = full.parent().unwrap();
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".vw-revert-hold-")
                {
                    std::fs::write(entry.path(), b"person's held edit\n").unwrap();
                }
            }
            std::fs::write(&moved_path, b"other file\n").unwrap();
        }));
    });
    let result = revert_all(&baseline, &["moved.txt"], || {});
    let message = result.unwrap_err().to_string();
    assert!(
        message.contains("Both were kept; the previous item is at .vw-revert-hold-"),
        "{message}"
    );
    assert_eq!(std::fs::read(f.repo.join("a.txt")).unwrap(), b"first\n");
    assert_eq!(
        std::fs::read(f.repo.join("moved.txt")).unwrap(),
        b"other file\n"
    );
}

#[cfg(windows)]
#[test]
fn a_failed_link_probe_cleanup_reports_its_retained_name_before_revert() {
    use std::os::windows::fs::symlink_file;
    let (f, _) = Fixture::new(&[("tracked", NOTES)], &[]);
    git(&f.repo, &["config", "core.symlinks", "true"]);
    if !crate::files::link_preflight::test_link_created(
        symlink_file(f.repo.join("tracked"), f.repo.join("link")),
        "review::followup_tests::a_failed_link_probe_cleanup_reports_its_retained_name_before_revert",
    ) {
        return;
    }
    git(&f.repo, &["add", "link"]);
    git(&f.repo, &["commit", "-qm", "link"]);
    let baseline = Baseline::take(
        crate::discover(&f.repo).unwrap().unwrap(),
        SessionDir::open(&f.base.join("data"), "probe").unwrap(),
    )
    .unwrap();
    std::fs::remove_file(f.repo.join("link")).unwrap();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    crate::files::LINK_CLEANUP_FAIL.with(|flag| flag.set(true));
    let result = revert_row(&baseline, "link", &[], || {});
    crate::files::LINK_CLEANUP_FAIL.with(|flag| flag.set(false));
    let left: Vec<_> = std::fs::read_dir(&f.repo)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with(".vw-revert-link-probe-"))
        .collect();
    assert_eq!(left.len(), 1);
    let name = left[0].to_string_lossy();
    assert_eq!(
        result.unwrap_err().to_string(),
        format!(
            "Revert did not start: Vibe Work could not remove its own temporary file {name} in {}. No other files were changed. Delete that file, then try Revert again.",
            baseline.repo().root.display()
        )
    );
    assert!(!f.repo.join("link").exists());
    assert_eq!(std::fs::read(f.repo.join("tracked")).unwrap(), NOTES);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
    std::fs::remove_file(f.repo.join(&left[0])).unwrap();
}

#[cfg(windows)]
#[test]
fn a_deleted_baseline_symlink_is_refused_if_the_link_probe_is_denied() {
    let (f, _) = Fixture::new(&[("a.txt", b"base\n")], &[]);
    git(&f.repo, &["config", "core.symlinks", "true"]);
    if !crate::files::link_preflight::test_link_created(
        std::os::windows::fs::symlink_file("a.txt", f.repo.join("z-link")),
        "review::followup_tests::a_deleted_baseline_symlink_is_refused_if_the_link_probe_is_denied",
    ) {
        return;
    }
    git(&f.repo, &["add", "z-link"]);
    git(&f.repo, &["commit", "-qm", "link"]);
    let baseline = Baseline::take(
        crate::discover(&f.repo).unwrap().unwrap(),
        SessionDir::open(&f.base.join("data"), "denied-link").unwrap(),
    )
    .unwrap();
    std::fs::remove_file(f.repo.join("z-link")).unwrap();
    let index = std::fs::read(f.repo.join(".git/index")).unwrap();
    let head = git_bytes(&f.repo, &["rev-parse", "HEAD"]);
    let names = || {
        let mut names: Vec<_> = std::fs::read_dir(&f.repo)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = names();
    crate::files::LINK_PROBE_DENY.with(|flag| flag.set(true));
    let result = revert_row(&baseline, "z-link", &[], || {});
    crate::files::LINK_PROBE_DENY.with(|flag| flag.set(false));
    assert_eq!(
        result.unwrap_err().to_string(),
        "Revert could not restore these symbolic links. No files were changed. Check that Git supports symbolic links and that this account can create them, then try again."
    );
    assert!(std::fs::symlink_metadata(f.repo.join("z-link")).is_err());
    assert_eq!(names(), before);
    assert_eq!(std::fs::read(f.repo.join("a.txt")).unwrap(), b"base\n");
    assert_eq!(std::fs::read(f.repo.join(".git/index")).unwrap(), index);
    assert_eq!(git_bytes(&f.repo, &["rev-parse", "HEAD"]), head);
}
