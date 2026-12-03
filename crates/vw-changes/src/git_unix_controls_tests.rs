//! A normal Worktree Git call still finishes with the person's filter and commit hook enabled.
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use crate::git::{Call, Index, Profile};

fn git(repo: &Path, args: &[&str]) {
    assert!(
        vw_platform::process_command::hidden("git")
            .current_dir(repo)
            .args(args)
            .status()
            .is_ok_and(|status| status.success()),
        "git {args:?} failed"
    );
}

#[test]
fn worktree_filter_and_repo_hook_finish_normally() {
    let root = std::env::temp_dir().join(format!("vw-git-controls-{}", std::process::id()));
    let repo = root.join("repo");
    assert!(std::fs::create_dir_all(&repo).is_ok());
    assert!(crate::prepare_root(&root.join("data")).is_ok());
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "--local", "user.name", "Test"]);
    git(
        &repo,
        &["config", "--local", "user.email", "test@example.invalid"],
    );
    let clean = root.join("clean-ran");
    let smudge = root.join("smudge-ran");
    let hook = root.join("hook-ran");
    git(
        &repo,
        &[
            "config",
            "--local",
            "filter.demo.clean",
            &format!("sh -c 'cat; touch {}'", clean.display()),
        ],
    );
    git(
        &repo,
        &[
            "config",
            "--local",
            "filter.demo.smudge",
            &format!("sh -c 'cat; touch {}'", smudge.display()),
        ],
    );
    assert!(std::fs::write(repo.join(".gitattributes"), "*.txt filter=demo\n").is_ok());
    assert!(std::fs::write(repo.join("note.txt"), "original\n").is_ok());
    assert!(
        Call::new(&repo, Index::User)
            .profile(Profile::Worktree)
            .args(["add", "--", ".gitattributes", "note.txt"])
            .timeout(Duration::from_secs(3))
            .run()
            .is_ok()
    );
    assert!(clean.exists(), "clean filter did not run");
    let hook_path = repo.join(".git/hooks/pre-commit");
    assert!(std::fs::write(&hook_path, format!("#!/bin/sh\ntouch {}\n", hook.display())).is_ok());
    assert!(std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o700)).is_ok());
    assert!(
        Call::new(&repo, Index::User)
            .profile(Profile::Worktree)
            .with_repo_hooks()
            .args(["commit", "-qm", "Save note"])
            .timeout(Duration::from_secs(3))
            .run()
            .is_ok()
    );
    assert!(hook.exists(), "the enabled repository hook did not run");
    assert!(std::fs::write(repo.join("note.txt"), "changed\n").is_ok());
    assert!(
        Call::new(&repo, Index::User)
            .profile(Profile::Worktree)
            .args(["checkout-index", "-f", "--", "note.txt"])
            .timeout(Duration::from_secs(3))
            .run()
            .is_ok()
    );
    assert!(smudge.exists(), "smudge filter did not run");
    assert!(std::fs::read_to_string(repo.join("note.txt")).is_ok_and(|text| text == "original\n"));
    assert!(std::fs::remove_dir_all(&root).is_ok());
}
