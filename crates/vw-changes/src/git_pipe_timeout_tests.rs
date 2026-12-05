//! A Git child can exit while its own child still holds an output pipe open.
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::ChangesError;
use crate::git::{Call, Index, TEST_CHILD_PID};
use crate::git_fifo_timeout_tests::{group, live, stop_group, stopped};

fn wait_started_git(root: &std::path::Path) -> u32 {
    let started = Instant::now();
    let git_pid = loop {
        let pid = TEST_CHILD_PID.load(Ordering::Relaxed);
        if pid != 0 {
            break pid;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "git was not started"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(std::fs::write(root.join("git.pid"), git_pid.to_string()).is_ok());
    git_pid
}

fn wait_descendant_pid(root: &std::path::Path) -> u32 {
    let started = Instant::now();
    loop {
        if let Ok(raw) = std::fs::read_to_string(root.join("descendant.pid"))
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            return pid;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "descendant pid was not written"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn run_isolated_open_pipe_test(tag: &str, env_var: &str, exact_name: &str, spawn_line: &str) {
    let root = std::env::temp_dir().join(format!("vw-git-{tag}-{}", std::process::id()));
    let bin = root.join("bin");
    assert!(std::fs::create_dir_all(&bin).is_ok());
    let script = bin.join("git");
    assert!(
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n{spawn_line}\necho $! > {}\nexit 0\n",
                root.join("descendant.pid").display()
            )
        )
        .is_ok()
    );
    assert!(std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).is_ok());
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let Ok(exe) = std::env::current_exe() else {
        panic!("test executable is unavailable");
    };
    let Ok(mut child) = vw_platform::process_command::hidden(exe)
        .args(["--exact", exact_name, "--nocapture"])
        .env(env_var, &root)
        .env("PATH", path)
        .process_group(0)
        .spawn()
    else {
        panic!("test child could not start");
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => panic!("wait for test child failed: {error}"),
        }
        if started.elapsed() > Duration::from_secs(5) {
            stop_group(child.id());
            let _ = child.wait();
            panic!("the open pipe test exceeded its bound");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let (Ok(raw_child), Ok(raw_git)) = (
        std::fs::read_to_string(root.join("descendant.pid")),
        std::fs::read_to_string(root.join("git.pid")),
    ) && let (Ok(descendant), Ok(git)) = (
        raw_child.trim().parse::<u32>(),
        raw_git.trim().parse::<u32>(),
    ) && live(descendant)
        && group(descendant) == Some(git)
    {
        stop_group(git);
    }
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(status.success(), "test child failed: {status}");
}

#[test]
fn exited_git_with_open_pipe_still_times_out() {
    if let Some(root) = std::env::var_os("VW_GIT_OPEN_PIPE_TEST_CHILD") {
        let root = PathBuf::from(root);
        assert!(crate::prepare_root(&root.join("data")).is_ok());
        TEST_CHILD_PID.store(0, Ordering::Relaxed);
        let repo = root.clone();
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let result = Call::new(&repo, Index::User)
                .args(["status"])
                .timeout(Duration::from_millis(300))
                .output();
            let _ = send.send(result);
        });
        wait_started_git(&root);
        let result = receive.recv_timeout(Duration::from_secs(2));
        assert!(
            matches!(result, Ok(Err(ChangesError::Timeout { .. }))),
            "result: {result:?}"
        );
        let pid = wait_descendant_pid(&root);
        assert!(
            stopped(pid),
            "Git's subprocess {pid} survived after Git exited"
        );
        return;
    }

    run_isolated_open_pipe_test(
        "open-pipe",
        "VW_GIT_OPEN_PIPE_TEST_CHILD",
        "git::pipe_timeout_tests::exited_git_with_open_pipe_still_times_out",
        "sleep 30 &",
    );
}

#[test]
fn exited_git_with_open_stderr_pipe_cancels_and_reaps_descendant() {
    if let Some(root) = std::env::var_os("VW_GIT_OPEN_STDERR_TEST_CHILD") {
        let root = PathBuf::from(root);
        assert!(crate::prepare_root(&root.join("data")).is_ok());
        TEST_CHILD_PID.store(0, Ordering::Relaxed);
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let repo = root.clone();
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let result = Call::new(&repo, Index::User)
                .args(["status"])
                .timeout(Duration::from_secs(10))
                .cancel_when(&cancel_bg)
                .output();
            let _ = send.send(result);
        });
        wait_started_git(&root);
        let pid = wait_descendant_pid(&root);
        std::thread::sleep(Duration::from_millis(50));
        cancel.store(true, Ordering::Relaxed);
        let result = receive.recv_timeout(Duration::from_secs(2));
        assert!(
            matches!(result, Ok(Err(ChangesError::Timeout { .. }))),
            "result: {result:?}"
        );
        assert!(
            stopped(pid),
            "Git's subprocess {pid} survived cancel after Git exited"
        );
        return;
    }

    run_isolated_open_pipe_test(
        "open-stderr",
        "VW_GIT_OPEN_STDERR_TEST_CHILD",
        "git::pipe_timeout_tests::exited_git_with_open_stderr_pipe_cancels_and_reaps_descendant",
        "(sleep 30 >&2) &",
    );
}

#[test]
fn normal_short_and_nonzero_git_outputs_finish_cleanly() {
    let root = std::env::temp_dir().join(format!("vw-git-normal-out-{}", std::process::id()));
    assert!(std::fs::create_dir_all(&root).is_ok());
    assert!(crate::prepare_root(&root.join("data")).is_ok());
    let repo = root.join("repo");
    assert!(std::fs::create_dir_all(&repo).is_ok());
    assert!(
        vw_platform::process_command::hidden("git")
            .args(["-C"])
            .arg(&repo)
            .args(["init", "-q"])
            .status()
            .is_ok_and(|s| s.success())
    );
    let ok = Call::new(&repo, Index::User)
        .args(["rev-parse", "--is-inside-work-tree"])
        .timeout(Duration::from_secs(5))
        .output();
    assert!(
        ok.as_ref()
            .is_ok_and(|o| o.ok() && o.stdout.starts_with(b"true")),
        "{ok:?}"
    );
    let bad = Call::new(&repo, Index::User)
        .args(["rev-parse", "--verify", "refs/heads/does-not-exist"])
        .timeout(Duration::from_secs(5))
        .output();
    assert!(bad.as_ref().is_ok_and(|o| !o.ok()), "{bad:?}");
    let _ = std::fs::remove_dir_all(&root);
}
