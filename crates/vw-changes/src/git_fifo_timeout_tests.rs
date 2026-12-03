//! Git itself may wait on an ignore FIFO named by the person's global config.
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::ChangesError;
use crate::git::{Call, Index, TEST_CHILD_PID};

pub(crate) fn stop_group(pid: u32) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

fn run(program: &str, cwd: &Path, args: &[&str]) {
    assert!(
        vw_platform::process_command::hidden(program)
            .current_dir(cwd)
            .args(args)
            .status()
            .is_ok_and(|status| status.success()),
        "{program} failed"
    );
}

pub(crate) fn group(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = stat.rsplit_once(") ")?.1;
    after_name.split_whitespace().nth(2)?.parse().ok()
}

pub(crate) fn live(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit_once(") ").map(|(_, rest)| rest.to_owned()))
        .is_some_and(|rest| !rest.starts_with('Z'))
}

pub(crate) fn stopped(pid: u32) -> bool {
    let started = Instant::now();
    while live(pid) {
        if started.elapsed() > Duration::from_secs(1) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn configured_global_ignore_fifo_times_out_and_reaps_git() {
    if let Some(root) = std::env::var_os("VW_GIT_FIFO_TEST_CHILD") {
        let root = PathBuf::from(root);
        assert!(crate::prepare_root(&root.join("data")).is_ok());
        let repo = root.join("repo");
        let (send, receive) = mpsc::channel();
        TEST_CHILD_PID.store(0, Ordering::Relaxed);
        std::thread::spawn(move || {
            let result = Call::new(&repo, Index::User)
                .args(["ls-files", "--others", "--exclude-standard", "-z"])
                .timeout(Duration::from_millis(300))
                .output();
            let _ = send.send(result);
        });
        let started = Instant::now();
        let pid = loop {
            let pid = TEST_CHILD_PID.load(Ordering::Relaxed);
            if pid != 0 {
                break pid;
            }
            if let Ok(result) = receive.try_recv() {
                panic!("git call finished before spawning: {result:?}");
            }
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "git was not started"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        let git_group = group(pid);
        let result = receive.recv_timeout(Duration::from_secs(2));
        assert!(
            matches!(result, Ok(Err(ChangesError::Timeout { .. }))),
            "result: {result:?}"
        );
        assert!(
            group(pid).is_none(),
            "timed-out git child {pid} was not reaped"
        );
        assert_eq!(
            git_group,
            Some(pid),
            "git did not have its own process group"
        );
        return;
    }

    let root = std::env::temp_dir().join(format!("vw-git-fifo-timeout-{}", std::process::id()));
    let repo = root.join("repo");
    let home = root.join("home");
    assert!(std::fs::create_dir_all(&repo).is_ok());
    assert!(std::fs::create_dir_all(&home).is_ok());
    run("git", &repo, &["init", "-q"]);
    assert!(std::fs::write(repo.join("notes.txt"), "untracked").is_ok());
    let fifo = root.join("global.ignore");
    let Some(fifo_text) = fifo.to_str() else {
        panic!("FIFO path is not UTF-8");
    };
    run("mkfifo", &root, &[fifo_text]);
    assert!(
        std::fs::write(
            home.join(".gitconfig"),
            format!("[core]\nexcludesFile = {}\n", fifo.display())
        )
        .is_ok()
    );
    let empty = root.join("empty.config");
    assert!(std::fs::write(&empty, "").is_ok());
    let Ok(exe) = std::env::current_exe() else {
        panic!("test executable is unavailable");
    };
    let Ok(mut child) = vw_platform::process_command::hidden(exe)
        .args([
            "--exact",
            "git_fifo_timeout_tests::configured_global_ignore_fifo_times_out_and_reaps_git",
            "--nocapture",
        ])
        .env("VW_GIT_FIFO_TEST_CHILD", &root)
        .env("HOME", &home)
        .env("GIT_CONFIG_GLOBAL", &empty)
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
            panic!("the FIFO held the test child past its bound");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(status.success(), "test child failed: {status}");
}

#[test]
fn timed_out_git_stops_its_subprocess_group() {
    if let Some(root) = std::env::var_os("VW_GIT_GROUP_TEST_CHILD") {
        let root = PathBuf::from(root);
        assert!(crate::prepare_root(&root.join("data")).is_ok());
        let result = Call::new(&root, Index::User)
            .args(["status"])
            .timeout(Duration::from_millis(300))
            .output();
        assert!(
            matches!(result, Err(ChangesError::Timeout { .. })),
            "result: {result:?}"
        );
        let Ok(raw_pid) = std::fs::read_to_string(root.join("descendant.pid")) else {
            panic!("subprocess pid was not written");
        };
        let Ok(pid): Result<u32, _> = raw_pid.trim().parse() else {
            panic!("subprocess pid is not numeric");
        };
        assert!(
            stopped(pid),
            "Git's subprocess {pid} survived the timeout; group={:?} git={}",
            group(pid),
            TEST_CHILD_PID.load(Ordering::Relaxed)
        );
        return;
    }

    let root = std::env::temp_dir().join(format!("vw-git-group-timeout-{}", std::process::id()));
    let bin = root.join("bin");
    assert!(std::fs::create_dir_all(&bin).is_ok());
    let script = bin.join("git");
    assert!(
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > {}\nwait\n",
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
        .args([
            "--exact",
            "git_fifo_timeout_tests::timed_out_git_stops_its_subprocess_group",
            "--nocapture",
        ])
        .env("VW_GIT_GROUP_TEST_CHILD", &root)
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
            panic!("the subprocess test exceeded its bound");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // On the old runner the helper's group contains the surviving sleep; it is ours to stop.
    if let Ok(raw) = std::fs::read_to_string(root.join("descendant.pid"))
        && let Ok(pid) = raw.trim().parse::<u32>()
        && live(pid)
        && group(pid) == Some(child.id())
    {
        stop_group(child.id());
    }
    assert!(std::fs::remove_dir_all(&root).is_ok());
    assert!(status.success(), "test child failed: {status}");
}
