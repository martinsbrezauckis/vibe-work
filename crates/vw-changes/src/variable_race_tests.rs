//! A project file replaced after its type check must not hold a Changes read.
use std::os::unix::fs::FileTypeExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use crate::files::{CheckedRoot, Content};
use crate::objects::hash_files;
use crate::read_fixed::AFTER_CHECK;
use crate::{Repo, SessionDir};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "vw-read-race-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    assert!(std::fs::create_dir_all(&path).is_ok());
    path
}

fn swap_to_fifo(path: &Path) {
    assert!(std::fs::remove_file(path).is_ok());
    assert!(
        vw_platform::process_command::hidden("mkfifo")
            .arg(path)
            .status()
            .is_ok_and(|status| status.success())
    );
}

fn set_swap_hook() {
    AFTER_CHECK.with(|hook| *hook.borrow_mut() = Some(Box::new(swap_to_fifo)));
}

fn is_fifo(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_fifo())
}

fn returns_within_two_seconds(run: impl FnOnce() -> bool + Send + 'static) -> bool {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(run());
    });
    receive
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or(false)
}

fn git(repo: &Path, args: &[&str]) {
    assert!(
        vw_platform::process_command::hidden("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .is_ok_and(|status| status.success())
    );
}

fn repo(root: &Path) -> Repo {
    Repo {
        root: root.to_path_buf(),
        git_dir: root.join(".git"),
        git_dir_id: match crate::origin::probe(&root.join(".git")) {
            Some(probe) => probe.id,
            None => panic!("git dir is missing"),
        },
        destination: crate::repo::ObjectDestination::resolve(&root.join(".git"))
            .unwrap_or_else(|| panic!("object destination is missing")),
        scope: String::new(),
        object_format: "sha1".into(),
        tracked_only: false,
    }
}

#[test]
fn eol_file_swapped_after_check_returns() {
    let root = root("eol");
    let path = root.join("a.txt");
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let checked = path.clone();
    let finished = returns_within_two_seconds(move || {
        set_swap_hook();
        crate::eol::read_regular(&checked).is_none()
    });
    let swapped = is_fifo(&path);
    assert!(std::fs::remove_file(&path).is_ok());
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let normal = crate::eol::read_regular(&path) == Some(b"plain\n".to_vec());
    assert!(std::fs::remove_file(&path).is_ok());
    let missing = crate::eol::read_regular(&path).is_none();
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        swapped && finished && normal && missing,
        "EOL read FIFO results: swapped={swapped} finished={finished} normal={normal} missing={missing}"
    );
}

#[test]
fn newline_hash_file_swapped_after_check_returns() {
    let root = root("hash");
    let worktree = root.join("repo");
    assert!(std::fs::create_dir_all(&worktree).is_ok());
    git(&worktree, &["init", "-q"]);
    let data = root.join("data");
    assert!(crate::prepare_root(&data).is_ok());
    let path = worktree.join("a\nb.txt");
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let checked = path.clone();
    let repository = repo(&worktree);
    let index = worktree.join(".git/index");
    let checked_index = index.clone();
    let finished = returns_within_two_seconds(move || {
        set_swap_hook();
        hash_files(&repository, &checked_index, &[checked]).is_err()
    });
    let swapped = is_fifo(&path);
    assert!(std::fs::remove_file(&path).is_ok());
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let normal = hash_files(&repo(&worktree), &index, std::slice::from_ref(&path))
        .is_ok_and(|ids| ids.len() == 1);
    assert!(std::fs::remove_file(&path).is_ok());
    let missing = hash_files(&repo(&worktree), &index, &[path]).is_err();
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        swapped && finished && normal && missing,
        "hash read FIFO results: swapped={swapped} finished={finished} normal={normal} missing={missing}"
    );
}

#[test]
fn ignored_file_swapped_after_check_returns() {
    let root = root("ignored");
    let worktree = root.join("repo");
    assert!(std::fs::create_dir_all(&worktree).is_ok());
    git(&worktree, &["init", "-q"]);
    assert!(std::fs::write(worktree.join(".gitignore"), b"*.log\n").is_ok());
    let path = worktree.join("a.log");
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let data = root.join("data");
    assert!(crate::prepare_root(&data).is_ok());
    let Ok(session) = SessionDir::open(&data, "s") else {
        panic!("the Changes session could not be created");
    };
    let index = session.current_index();
    let repository = repo(&worktree);
    let finished = returns_within_two_seconds(move || {
        set_swap_hook();
        crate::ignored_start::take(&repository, &session, &index).is_ok()
            && matches!(
                crate::ignored_start::load(&session),
                crate::ignored_start::Record::Unavailable
            )
    });
    let swapped = is_fifo(&path);
    assert!(std::fs::remove_file(&path).is_ok());
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let Ok(session) = SessionDir::open(&data, "s") else {
        panic!("the Changes session could not be reopened");
    };
    let normal = crate::ignored_start::take(&repo(&worktree), &session, &session.current_index())
        .is_ok()
        && matches!(
            crate::ignored_start::load(&session),
            crate::ignored_start::Record::Present(record) if record.contains(b"a.log", false)
        );
    assert!(std::fs::remove_file(&path).is_ok());
    let missing = crate::ignored_start::take(&repo(&worktree), &session, &session.current_index())
        .is_ok()
        && matches!(
            crate::ignored_start::load(&session),
            crate::ignored_start::Record::Present(record) if !record.contains(b"a.log", false)
        );
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        swapped && finished && normal && missing,
        "ignored read FIFO results: swapped={swapped} finished={finished} normal={normal} missing={missing}"
    );
}

fn checked_root(path: &Path) -> CheckedRoot {
    let Ok(file) = std::fs::File::open(path) else {
        panic!("the root directory could not be opened");
    };
    let Ok((identity, _)) = vw_platform::final_path::identity(&file) else {
        panic!("the root directory could not be identified");
    };
    let Ok(root) = CheckedRoot::open(path, identity.components()) else {
        panic!("the checked root could not be opened");
    };
    root
}

#[test]
fn anchored_identity_swapped_after_check_returns() {
    let root = root("identity");
    let path = root.join("a.txt");
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let checked = root.clone();
    let finished = returns_within_two_seconds(move || {
        set_swap_hook();
        crate::files::identity(&checked_root(&checked), b"a.txt").is_err()
    });
    let swapped = is_fifo(&path);
    assert!(std::fs::remove_file(&path).is_ok());
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let normal =
        crate::files::identity(&checked_root(&root), b"a.txt").is_ok_and(|id| id.is_some());
    assert!(std::fs::remove_file(&path).is_ok());
    let missing =
        crate::files::identity(&checked_root(&root), b"a.txt").is_ok_and(|id| id.is_none());
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        swapped && finished && normal && missing,
        "anchored identity FIFO results: swapped={swapped} finished={finished} normal={normal} missing={missing}"
    );
}

#[test]
fn anchored_content_swapped_after_check_returns() {
    let root = root("content");
    let path = root.join("a.txt");
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let checked = root.clone();
    let finished = returns_within_two_seconds(move || {
        set_swap_hook();
        crate::files::content_id(&checked_root(&checked), b"a.txt", "sha1", 1024).is_err()
    });
    let swapped = is_fifo(&path);
    assert!(std::fs::remove_file(&path).is_ok());
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let normal = crate::files::content_id(&checked_root(&root), b"a.txt", "sha1", 1024)
        .is_ok_and(|content| matches!(content, Content::Id(_)));
    assert!(std::fs::remove_file(&path).is_ok());
    let missing = crate::files::content_id(&checked_root(&root), b"a.txt", "sha1", 1024)
        .is_ok_and(|content| matches!(content, Content::Absent));
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        swapped && finished && normal && missing,
        "anchored content FIFO results: swapped={swapped} finished={finished} normal={normal} missing={missing}"
    );
}

#[test]
fn control_file_over_16mib_is_refused_by_read_regular() {
    let root = root("regular-limit");
    let path = root.join("large-control");
    let over_limit = vec![b'#'; (16 << 20) + 1];
    assert!(std::fs::write(&path, over_limit).is_ok());
    let result = crate::read_fixed::regular(&path);
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        result.is_err(),
        "control files over 16 MiB must be refused without unbounded read"
    );
}

#[test]
fn direct_variable_read_fires_after_check_and_refuses_swapped_fifo() {
    let root = root("variable-direct");
    let path = root.join("var.txt");
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let checked = path.clone();
    let finished = returns_within_two_seconds(move || {
        set_swap_hook();
        crate::read_fixed::variable(&checked, None).is_err()
    });
    let swapped = is_fifo(&path);
    AFTER_CHECK.with(|hook| *hook.borrow_mut() = None);
    assert!(std::fs::remove_file(&path).is_ok());
    assert!(std::fs::write(&path, b"plain\n").is_ok());
    let limited = crate::read_fixed::variable(&path, Some(4)).is_err();
    let normal =
        crate::read_fixed::variable(&path, Some(16)).is_ok_and(|bytes| bytes == b"plain\n");
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        swapped && finished && limited && normal,
        "direct variable read FIFO results: swapped={swapped} finished={finished} limited={limited} normal={normal}"
    );
}

#[test]
fn read_regular_swapped_after_check_refuses_fifo_and_allows_valid_file() {
    let root = root("regular-fifo");
    let path = root.join(".gitignore");
    assert!(std::fs::write(&path, b"*.tmp\n").is_ok());
    let checked = path.clone();
    let finished = returns_within_two_seconds(move || {
        set_swap_hook();
        crate::read_fixed::regular(&checked).is_err()
    });
    let swapped = is_fifo(&path);
    AFTER_CHECK.with(|hook| *hook.borrow_mut() = None);
    assert!(std::fs::remove_file(&path).is_ok());
    assert!(std::fs::write(&path, b"*.tmp\n").is_ok());
    let normal = crate::read_fixed::regular(&path).is_ok_and(|bytes| bytes == b"*.tmp\n");
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(
        swapped && finished && normal,
        "regular control read FIFO results: swapped={swapped} finished={finished} normal={normal}"
    );
}

#[test]
fn read_blobs_bounded_refuses_output_over_cap() {
    let root = root("blobs-cap");
    let worktree = root.join("repo");
    assert!(std::fs::create_dir_all(&worktree).is_ok());
    git(&worktree, &["init", "-q"]);
    let data = root.join("data");
    assert!(crate::prepare_root(&data).is_ok());
    let payload = vec![b'x'; 1024];
    let repository = repo(&worktree);
    let index = worktree.join(".git/index");
    let id = match crate::objects::hash_bytes(&repository, &index, &payload) {
        Ok(id) => id,
        Err(err) => panic!("hash_bytes should store the test blob: {err}"),
    };
    let rejected = crate::objects::read_blobs_bounded(&repository, &index, &[id.as_str()], 64);
    let accepted = crate::objects::read_blobs_bounded(&repository, &index, &[id.as_str()], 4096);
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(matches!(
        rejected,
        Err(crate::ChangesError::BaselineLost(_))
    ));
    assert!(accepted.is_ok_and(|blobs| blobs.get(&id).is_some_and(|b| b == &payload)));
}
