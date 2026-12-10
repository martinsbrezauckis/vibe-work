//! Bounded checks for the filesystem case probe when Git names are special files.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::{CaseRules, case_rules};
use crate::not_run::not_run;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "vw-case-probe-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(std::fs::create_dir(&path).is_ok());
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        assert!(std::fs::remove_dir_all(&self.0).is_ok());
    }
}

fn fifo(path: &Path) {
    assert!(
        Command::new("mkfifo")
            .arg(path)
            .status()
            .is_ok_and(|status| status.success())
    );
}

fn assert_unknown_without_wait(root: &Path) {
    let (send, receive) = std::sync::mpsc::channel();
    let root = root.to_path_buf();
    std::thread::spawn(move || {
        let _ = send.send(case_rules(&root));
    });
    let Ok(result) = receive.recv_timeout(Duration::from_secs(2)) else {
        panic!("the case probe waited on a special .git entry");
    };
    assert!(matches!(result, CaseRules::Unknown));
}

#[test]
fn upper_case_git_fifo_does_not_wait() {
    let root = TempRoot::new();
    assert!(std::fs::create_dir(root.0.join(".git")).is_ok());
    if std::fs::symlink_metadata(root.0.join(".GIT")).is_ok() {
        not_run!("needs a volume where .GIT and .git are two names: this volume aliases them");
        return;
    }
    fifo(&root.0.join(".GIT"));
    assert_unknown_without_wait(&root.0);
}

#[test]
fn lower_case_git_fifo_does_not_wait() {
    let root = TempRoot::new();
    fifo(&root.0.join(".git"));
    assert_unknown_without_wait(&root.0);
}

#[test]
fn upper_case_git_symlink_to_fifo_does_not_wait() {
    let root = TempRoot::new();
    assert!(std::fs::create_dir(root.0.join(".git")).is_ok());
    if std::fs::symlink_metadata(root.0.join(".GIT")).is_ok() {
        not_run!("needs a volume where .GIT and .git are two names: this volume aliases them");
        return;
    }
    fifo(&root.0.join("pipe"));
    assert!(std::os::unix::fs::symlink("pipe", root.0.join(".GIT")).is_ok());
    assert_unknown_without_wait(&root.0);
}

#[test]
fn plain_folder_is_sensitive() {
    let root = TempRoot::new();
    assert!(matches!(case_rules(&root.0), CaseRules::Sensitive));
}

#[test]
fn regular_gitfile_keeps_the_volumes_case_rule() {
    let root = TempRoot::new();
    assert!(std::fs::write(root.0.join(".git"), "gitdir: elsewhere\n").is_ok());
    let aliases = std::fs::symlink_metadata(root.0.join(".GIT")).is_ok();
    assert_eq!(
        matches!(case_rules(&root.0), CaseRules::Insensitive),
        aliases
    );
}

#[test]
fn plain_folder_gitignore_fifo_does_not_wait() {
    let root = TempRoot::new();
    fifo(&root.0.join(".gitignore"));
    let (send, receive) = std::sync::mpsc::channel();
    let folder = root.0.clone();
    std::thread::spawn(move || {
        let _ = send.send(crate::plain::plan_init(&folder).is_ok());
    });
    let Ok(result) = receive.recv_timeout(Duration::from_secs(2)) else {
        panic!("planning a plain folder waited on a special .gitignore");
    };
    assert!(result);
}
