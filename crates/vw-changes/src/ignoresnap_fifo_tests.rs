//! A project-configured global ignore FIFO must not hold the Changes snapshot.
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use super::{Entries, IgnoreSnapshot, Repo, SessionDir};

fn git(repo: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .is_ok_and(|status| status.success())
    );
}

#[test]
fn configured_global_ignore_fifo_does_not_wait_for_snapshot() {
    let root = std::env::temp_dir().join(format!("vw-global-fifo-{}", std::process::id()));
    let worktree = root.join("repo");
    assert!(std::fs::create_dir_all(&worktree).is_ok());
    git(&worktree, &["init", "-q"]);
    let fifo = worktree.join("global.ignore");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|status| status.success())
    );
    git(
        &worktree,
        &[
            "config",
            "--local",
            "core.excludesFile",
            &fifo.to_string_lossy(),
        ],
    );
    let data = root.join("data");
    assert!(crate::prepare_root(&data).is_ok());
    let Ok(session) = SessionDir::open(&data, "s") else {
        panic!("the Changes session could not be created");
    };
    let repo = Repo {
        root: worktree.clone(),
        git_dir: worktree.join(".git"),
        git_dir_id: crate::origin::probe(&worktree.join(".git"))
            .expect("git dir")
            .id,
        destination: crate::repo::ObjectDestination::resolve(&worktree.join(".git"))
            .expect("object destination"),
        scope: String::new(),
        object_format: "sha1".into(),
        tracked_only: false,
    };
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let result = (|| -> Result<bool, String> {
            let snapshot = IgnoreSnapshot::take(&repo, &session, &Entries::new())
                .map_err(|error| error.to_string())?;
            let empty = std::fs::read(&snapshot.global)
                .map_err(|error| error.to_string())?
                .is_empty();
            std::fs::remove_file(&fifo).map_err(|error| error.to_string())?;
            std::fs::write(&fifo, b"*.tmp\n").map_err(|error| error.to_string())?;
            let snapshot = IgnoreSnapshot::take(&repo, &session, &Entries::new())
                .map_err(|error| error.to_string())?;
            let normal =
                std::fs::read(&snapshot.global).map_err(|error| error.to_string())? == b"*.tmp\n";
            std::fs::remove_file(&fifo).map_err(|error| error.to_string())?;
            let snapshot = IgnoreSnapshot::take(&repo, &session, &Entries::new())
                .map_err(|error| error.to_string())?;
            let missing = std::fs::read(&snapshot.global)
                .map_err(|error| error.to_string())?
                .is_empty();
            Ok(empty && normal && missing)
        })();
        let _ = send.send(result);
    });
    let result = receive.recv_timeout(Duration::from_secs(30));
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&root);
        panic!("a configured global ignore FIFO held the Changes snapshot");
    }
    // Let the thread finish before removing `&root` so cleanup does not race thread teardown.
    let result = result.unwrap();
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(matches!(result, Ok(true)), "snapshot result: {result:?}");
}
