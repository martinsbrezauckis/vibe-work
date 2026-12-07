//! Unix stop tests with owned shell and sleep fixtures.
use super::*;
use crate::registry::{OwnProcess, ProcessClass, ProcessGroup};
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, getpgid};
use std::io::{self, BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);

fn wait_for_exit(child: &mut Child) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + FIXTURE_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "fixture process {} did not exit within {FIXTURE_TIMEOUT:?}",
                    child.id()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct ShellFixture {
    shell: Child,
    control: UnixStream,
    descendant: Option<ProcessRef>,
}

impl ShellFixture {
    fn spawn(setup: &str, action: &str) -> io::Result<(Self, ProcessRef, ProcessRef)> {
        // Bash's job control (set -m) groups the background sleep separately while keeping it
        // a direct child. Until Rust has its identity, EOF tells Bash to kill and reap its job.
        let script = format!(
            r#"{setup}
sleep 60 </dev/null >/dev/null 2>&1 &
printf '%s\n' "$!"
if read -r -t 10 action && [ "$action" = wait ]; then
    wait
elif [ "$action" != exit ]; then
    kill -KILL "$!" 2>/dev/null
    wait "$!" 2>/dev/null
fi"#
        );
        let (control, shell_io) = UnixStream::pair()?;
        control.set_read_timeout(Some(FIXTURE_TIMEOUT))?;
        control.set_write_timeout(Some(FIXTURE_TIMEOUT))?;
        let shell = Command::new("/bin/bash")
            .args(["-c", &script])
            .env_remove("BASH_ENV")
            .process_group(0)
            .stdin(Stdio::from(OwnedFd::from(shell_io.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(shell_io)))
            .spawn()?;
        let mut fixture = Self {
            shell,
            control,
            descendant: None,
        };
        let target = crate::identity(fixture.shell.id())
            .ok_or_else(|| io::Error::other("fixture shell is no longer alive"))?;
        let mut output = String::new();
        BufReader::new(&fixture.control)
            .read_line(&mut output)
            .map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("read the fixture child PID within {FIXTURE_TIMEOUT:?}: {err}"),
                )
            })?;
        let pid = output
            .trim()
            .parse()
            .map_err(|_| io::Error::other("fixture shell did not report a child PID"))?;
        let descendant = crate::identity(pid)
            .ok_or_else(|| io::Error::other("fixture child is no longer alive"))?;
        fixture.descendant = Some(descendant);
        (&fixture.control).write_all(action.as_bytes())?;
        Ok((fixture, target, descendant))
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        wait_for_exit(&mut self.shell)
    }
}

impl Drop for ShellFixture {
    fn drop(&mut self) {
        let _ = self.control.shutdown(Shutdown::Write);
        if let Some(descendant) = self.descendant
            && let Ok(pid) = i32::try_from(descendant.pid)
            && crate::os::is_alive(descendant)
        {
            let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        }
        if wait_for_exit(&mut self.shell).is_err() && self.descendant.is_some() {
            let _ = self.shell.kill();
            let _ = wait_for_exit(&mut self.shell);
        }
    }
}

fn has_own_group(pid: u32) -> nix::Result<bool> {
    let pid = Pid::from_raw(i32::try_from(pid).map_err(|_| nix::errno::Errno::EINVAL)?);
    Ok(getpgid(Some(pid))? == pid)
}

#[test]
fn exit_between_authorized_snapshot_and_pin_is_already_gone() {
    let mut child = Command::new("sleep")
        .arg("600")
        .process_group(0)
        .spawn()
        .unwrap();
    let target = crate::identity(child.id()).unwrap();
    let inputs = Inputs {
        own: vec![OwnProcess {
            session_id: Some("first".into()),
            process: target,
            group: ProcessGroup::Unix { pgid: target.pid },
            class: ProcessClass::Agent,
            label: "fixture".into(),
            keep_running: false,
        }],
        ..Inputs::default()
    };
    let result = stop_inner(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &StopConfig::default(),
        Some("first"),
        || {
            child.kill().unwrap();
            wait_for_exit(&mut child).expect("wait for the killed target to exit");
        },
    )
    .unwrap();
    assert!(
        result.already_gone,
        "no signal was sent by the monitor: {result:?}"
    );
    assert!(result.gone);
}

/// The target ends before it is pinned while a member of its group still runs: Core must still refuse an upstream
/// Stop (`already_gone`), but the live member is reported as remaining, so nothing says it was stopped.
#[test]
fn target_gone_before_the_pin_reports_the_member_that_still_runs() {
    let (mut shell, target, member) =
        ShellFixture::spawn("", "wait\n").expect("start the same-group fixture");
    let inputs = Inputs {
        own: vec![OwnProcess {
            session_id: Some("first".into()),
            process: target,
            group: ProcessGroup::Unix { pgid: target.pid },
            class: ProcessClass::Agent,
            label: "fixture".into(),
            keep_running: false,
        }],
        ..Inputs::default()
    };
    let result = stop_inner(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &StopConfig::default(),
        Some("first"),
        || {
            shell.shell.kill().unwrap();
            shell.wait().expect("wait for the killed shell to exit");
        },
    );
    let still_alive = crate::os::is_alive(member);
    let result = result.unwrap();
    assert!(still_alive, "this call sent no signal to the member");
    assert!(result.already_gone, "{result:?}");
    assert_eq!(result.remaining, vec![member.pid]);
    assert!(!result.gone);
}

#[test]
fn stop_group_kills_sigterm_ignoring_descendant_and_waits_until_empty() {
    let (mut shell, target, descendant) =
        ShellFixture::spawn("trap '' TERM", "wait\n").expect("start the SIGTERM-ignoring fixture");
    let config = StopConfig {
        term_grace: Duration::from_millis(150),
        kill_grace: Duration::from_secs(2),
        poll: Duration::from_millis(25),
    };
    let outcome = stop_group(target.pid, Some(target), &config).unwrap();
    assert!(outcome.gone, "{outcome:?}");
    assert!(!outcome.left_group, "{outcome:?}");
    shell.wait().expect("wait for the stopped shell to exit");
    assert!(!crate::os::is_alive(target));
    assert!(!crate::os::is_alive(descendant));
}

#[test]
fn stop_group_detects_descendant_that_left_its_group() {
    let (mut shell, target, escaped) =
        ShellFixture::spawn("set -m", "wait\n").expect("start the escaped-child fixture");
    assert!(
        has_own_group(escaped.pid).expect("fixture child still has a process group"),
        "job control did not give the fixture child its own process group"
    );
    let config = StopConfig {
        term_grace: Duration::from_millis(150),
        kill_grace: Duration::from_secs(2),
        poll: Duration::from_millis(25),
    };
    let outcome = stop_group(target.pid, Some(target), &config).unwrap();
    assert!(
        outcome.gone,
        "the server's own group still stopped: {outcome:?}"
    );
    assert!(
        outcome.left_group,
        "escaped descendant must be flagged: {outcome:?}"
    );
    shell.wait().expect("wait for the stopped shell to exit");
    assert!(
        crate::os::is_alive(escaped),
        "escaped descendant outside the server's group was not falsely signalled"
    );
}

#[test]
fn stop_group_tree_stops_a_descendant_that_left_the_group() {
    let (mut shell, target, escaped) =
        ShellFixture::spawn("set -m", "wait\n").expect("start the escaped-child fixture");
    let config = StopConfig {
        term_grace: Duration::from_millis(150),
        kill_grace: Duration::from_secs(2),
        poll: Duration::from_millis(25),
    };
    let outcome = stop_group_tree(target.pid, Some(target), &config).unwrap();
    assert!(outcome.gone, "{outcome:?}");
    shell.wait().expect("wait for the stopped shell to exit");
    assert!(
        !crate::os::is_alive(escaped),
        "the escaped child must be stopped"
    );
    // This shell ends as soon as its child dies, so the leader is already gone when the group is checked:
    // the receipt stays conservative (`left_group`) because nothing can prove what else was re-parented.
    // A leader that stays up (the connector case) is confirmed; the vw-core-api bridge tests cover that.
    assert!(outcome.left_group, "{outcome:?}");
}

/// Without a pidfd a descendant is never signalled by raw pid (the pid could have been reused): it is left
/// alone and the receipt keeps the warning, while the ordinary group stop still ends the server's group.
#[cfg(target_os = "linux")]
#[test]
fn stop_group_tree_leaves_a_descendant_alone_when_its_pidfd_cannot_be_opened() {
    let (mut shell, target, escaped) =
        ShellFixture::spawn("set -m", "wait\n").expect("start the escaped-child fixture");
    let config = StopConfig {
        term_grace: Duration::from_millis(150),
        kill_grace: Duration::from_secs(2),
        poll: Duration::from_millis(25),
    };
    crate::signal::pidfd_fail_hook::set(true);
    let outcome = stop_group_tree(target.pid, Some(target), &config);
    crate::signal::pidfd_fail_hook::set(false);
    let outcome = outcome.unwrap();
    assert!(outcome.gone, "the group stop still runs: {outcome:?}");
    assert!(
        outcome.left_group,
        "the survivor must be reported: {outcome:?}"
    );
    shell.wait().expect("wait for the stopped shell to exit");
    assert!(
        crate::os::is_alive(escaped),
        "no pidfd: the descendant must not be signalled by raw pid"
    );
}

#[test]
fn stop_group_tree_keeps_the_warning_when_the_leader_is_already_gone() {
    let (mut shell, target, escaped) =
        ShellFixture::spawn("set -m", "exit\n").expect("start the exiting-parent fixture");
    assert!(shell.wait().expect("wait for the parent shell").success());
    let outcome = stop_group_tree(target.pid, Some(target), &StopConfig::default()).unwrap();
    assert!(outcome.left_group, "{outcome:?}");
    assert!(
        crate::os::is_alive(escaped),
        "a helper whose leader is gone is not reachable and must not be signalled by pid guess"
    );
}

#[test]
fn stop_group_does_not_confirm_after_detached_helpers_parent_exits() {
    let (mut shell, target, escaped) =
        ShellFixture::spawn("set -m", "exit\n").expect("start the exiting-parent fixture");
    assert!(
        shell.wait().expect("wait for the parent shell").success(),
        "parent did not exit successfully"
    );
    assert!(
        has_own_group(escaped.pid).expect("fixture child still has a process group"),
        "job control did not give the fixture child its own process group"
    );

    let outcome = stop_group(target.pid, Some(target), &StopConfig::default()).unwrap();
    assert!(
        outcome.left_group,
        "stop was falsely confirmed: {outcome:?}"
    );
    assert!(
        crate::os::is_alive(escaped),
        "the detached helper should be outside the group"
    );
}

#[test]
fn stop_group_refuses_app_own_group_and_invalid_pgid() {
    let own_pgid = u32::try_from(nix::unistd::getpgrp().as_raw()).unwrap();
    let own_group = stop_group(own_pgid, None, &StopConfig::default());
    if own_pgid < 2 {
        assert!(
            matches!(own_group, Err(StopError::Refused(StopRefusal::InvalidPid { pid }))
                if pid == u64::from(own_pgid)),
            "{own_group:?}"
        );
        // A container's init group is already invalid. Check the own-group refusal
        // in a child whose group is valid and whose only test is this one.
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "stop::signal_tests::stop_group_refuses_app_own_group_and_invalid_pgid",
            ])
            .process_group(0)
            .output()
            .expect("run the refusal test in a valid process group");
        let stdout = String::from_utf8_lossy(&child.stdout);
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(
            child.status.success() && stdout.contains("1 passed; 0 failed"),
            "{}\n{stdout}\n{stderr}",
            child.status
        );
    } else {
        assert!(
            matches!(
                own_group,
                Err(StopError::Refused(StopRefusal::SharesAppGroup { .. }))
            ),
            "{own_group:?}"
        );
    }
    assert!(matches!(
        stop_group(1, None, &StopConfig::default()),
        Err(StopError::Refused(StopRefusal::InvalidPid { pid: 1 }))
    ));
}
