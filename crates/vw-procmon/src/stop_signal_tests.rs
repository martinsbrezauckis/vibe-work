//! Unix stop tests with owned shell and sleep fixtures.
use super::*;
use crate::registry::{OwnProcess, ProcessClass, ProcessGroup};
use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, getpgid};
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus};

const FIXTURE_TIMEOUT: Duration = Duration::from_secs(5);

use crate::test_spawn::spawn as spawn_serial;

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

#[path = "stop_signal_tests/fixture.rs"]
mod fixture;
use fixture::ShellFixture;

fn has_own_group(pid: u32) -> nix::Result<bool> {
    let pid = Pid::from_raw(i32::try_from(pid).map_err(|_| nix::errno::Errno::EINVAL)?);
    Ok(getpgid(Some(pid))? == pid)
}

#[test]
fn exit_between_authorized_snapshot_and_pin_is_already_gone() {
    let mut child = spawn_serial(Command::new("sleep").arg("600").process_group(0)).unwrap();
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
        &test_registry(&inputs),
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
        &test_registry(&inputs),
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

fn agent_shell(session: &str, process: ProcessRef) -> OwnProcess {
    OwnProcess {
        session_id: Some(session.into()),
        process,
        group: ProcessGroup::Unix { pgid: process.pid },
        class: ProcessClass::Agent,
        label: "process_start".into(),
        keep_running: false,
    }
}

fn test_registry(inputs: &Inputs) -> crate::OwnProcessRegistry {
    let registry = crate::OwnProcessRegistry::default();
    for own in &inputs.own {
        let _ = registry.register(own.clone());
    }
    registry
}

/// A saved registration has no original process handle after restart. The existing refusal leaves the current
/// process at that PID running, even if its process-table identity still matches the saved one.
#[test]
fn a_restored_registration_cannot_grant_automatic_stop() {
    let mut child = spawn_serial(Command::new("sleep").arg("600").process_group(0)).unwrap();
    let target = crate::identity(child.id()).unwrap();
    let registry = crate::OwnProcessRegistry::default();
    let own = agent_shell("first", target);
    let _ = registry.register_restored(own.clone());
    let inputs = Inputs {
        own: vec![own],
        ..Inputs::default()
    };
    let result = stop(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &registry,
        &fast(),
    );
    let still_alive = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        matches!(
            result,
            Err(StopError::Refused(StopRefusal::NotProven { .. }))
        ),
        "{result:?}"
    );
    assert!(still_alive, "the process was signalled");
}

fn fast() -> StopConfig {
    StopConfig {
        term_grace: Duration::from_millis(150),
        kill_grace: Duration::from_secs(2),
        poll: Duration::from_millis(25),
    }
}

/// A program of the same login session that joins the group after the plan was made was never proven: a numeric
/// group signal reached it, the per-member signals do not.
#[test]
fn a_process_that_joins_the_group_after_the_plan_is_not_signalled() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let (_shell, target, member) =
        ShellFixture::spawn("", "wait\n").expect("start the group fixture");
    let inputs = Inputs {
        own: vec![agent_shell("first", target)],
        ..Inputs::default()
    };
    let joiner: Rc<RefCell<Option<Child>>> = Rc::default();
    let hook = Rc::clone(&joiner);
    let group = i32::try_from(target.pid).expect("a pid");
    let result = stop_inner(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &test_registry(&inputs),
        &fast(),
        Some("first"),
        move || {
            *hook.borrow_mut() = Some(
                spawn_serial(Command::new("sleep").arg("600").process_group(group))
                    .expect("start the joiner"),
            );
        },
    );
    let mut joiner = joiner.take().expect("the joiner started after the plan");
    let still_runs = joiner.try_wait().expect("poll the joiner").is_none();
    let _ = joiner.kill();
    let _ = joiner.wait();
    let outcome = result.expect("the stop");
    assert!(outcome.gone, "{outcome:?}");
    assert!(
        !crate::os::is_alive(member),
        "the proven member was stopped"
    );
    assert!(still_runs, "a process that was never proven was signalled");
}

/// Between the target's TERM and anything else the last other original member ends and an unrelated program
/// starts: no group id is signalled at all, and the unrelated program is left alone.
#[test]
fn no_group_id_is_signalled_and_an_unrelated_program_is_left_alone() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let (_shell, target, member) =
        ShellFixture::spawn("", "wait\n").expect("start the group fixture");
    let inputs = Inputs {
        own: vec![agent_shell("first", target)],
        ..Inputs::default()
    };
    let unrelated: Rc<RefCell<Option<Child>>> = Rc::default();
    let hook = Rc::clone(&unrelated);
    crate::signal::pause_hook::set(move || {
        let _ = kill(
            Pid::from_raw(i32::try_from(member.pid).expect("a pid")),
            Signal::SIGKILL,
        );
        let deadline = Instant::now() + FIXTURE_TIMEOUT;
        while crate::os::is_alive(member) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        *hook.borrow_mut() = Some(
            spawn_serial(Command::new("sleep").arg("600").process_group(0))
                .expect("start the unrelated program"),
        );
    });
    let before = crate::signal::group_signals::count();
    let result = stop(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &test_registry(&inputs),
        &fast(),
    );
    let sent = crate::signal::group_signals::count() - before;
    let mut other = unrelated.take().expect("the pause hook ran");
    let other_runs = other.try_wait().expect("poll").is_none();
    let _ = other.kill();
    let _ = other.wait();
    let outcome = result.expect("the stop");
    assert_eq!(sent, 0, "a numeric group signal was sent");
    assert!(outcome.gone, "{outcome:?}");
    assert!(other_runs, "an unrelated program was signalled");
}

/// A member that was proven when the plan was made leaves the group before its handle is opened (the same process
/// in another group, as a program that reused its pid within one clock tick would appear): it is judged again while
/// its handle is held, found outside the group, and never signalled.
#[test]
fn a_member_that_is_no_longer_in_the_group_when_its_handle_is_open_is_not_signalled() {
    let file = std::env::temp_dir().join(format!(
        "vw-procmon-leaver-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    // The member installs its handler, then tells its pid; USR1 moves it into a group of its own.
    let setup = format!(
        "perl -e '$SIG{{USR1}} = sub {{ setpgrp(0, 0) }}; open(F, \">{path}.tmp\"); print F \"$$\\n\"; close(F); rename(\"{path}.tmp\", \"{path}\"); sleep 1 while 1' </dev/null >/dev/null 2>&1 &",
        path = file.display()
    );
    let (_shell, target, _sleeper) =
        ShellFixture::spawn(&setup, "wait\n").expect("start the group fixture");
    let deadline = Instant::now() + FIXTURE_TIMEOUT;
    let pid: u32 = loop {
        if let Some(pid) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "the member did not start");
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = std::fs::remove_file(&file);
    let member = crate::identity(pid).expect("the member runs");
    let inputs = Inputs {
        own: vec![agent_shell("first", target)],
        ..Inputs::default()
    };
    let raw = Pid::from_raw(i32::try_from(pid).expect("a pid"));
    let result = stop_inner(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &test_registry(&inputs),
        &fast(),
        Some("first"),
        move || {
            // After the plan, before any handle is opened.
            kill(raw, Signal::SIGUSR1).expect("tell the member to leave");
            let deadline = Instant::now() + FIXTURE_TIMEOUT;
            while getpgid(Some(raw)).ok() != Some(raw) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        },
    );
    let survived = crate::os::is_alive(member);
    let _ = kill(raw, Signal::SIGKILL);
    let outcome = result.expect("the stop");
    assert!(outcome.gone, "{outcome:?}");
    assert!(
        survived,
        "a member outside the group was signalled through a handle opened after the plan"
    );
}

/// A member that ends and is reaped between its handle being opened and its TERM gets no TERM delivered: it is not
/// reported as signalled, and nothing is claimed about it (it is never named as the ancestor of anything either).
#[test]
fn a_member_whose_term_was_not_delivered_is_not_reported_as_signalled() {
    let (_shell, target, member) =
        ShellFixture::spawn("", "wait\n").expect("start the group fixture");
    let inputs = Inputs {
        own: vec![agent_shell("first", target)],
        ..Inputs::default()
    };
    let raw = Pid::from_raw(i32::try_from(member.pid).expect("a pid"));
    crate::signal::pause_hook::set(move || {
        // After the target's TERM, before the other members': the member ends and is reaped.
        let _ = kill(raw, Signal::SIGKILL);
        let deadline = Instant::now() + FIXTURE_TIMEOUT;
        while Instant::now() < deadline {
            let gone =
                crate::os::snapshot().is_ok_and(|table| !table.processes.contains_key(&member.pid));
            if gone {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let outcome = stop(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &test_registry(&inputs),
        &fast(),
    )
    .expect("the stop");
    assert!(outcome.gone, "{outcome:?}");
    assert_eq!(
        outcome.members,
        vec![target.pid],
        "a member that got no TERM was reported as signalled"
    );
}

/// Makes `pidfd_open` fail on this thread for as long as it lives.
#[cfg(target_os = "linux")]
struct PidfdFails;

#[cfg(target_os = "linux")]
impl PidfdFails {
    fn with(errno: rustix::io::Errno) -> Self {
        crate::signal::pidfd_fail_hook::set_errno(errno.raw_os_error());
        Self
    }
}

#[cfg(target_os = "linux")]
impl Drop for PidfdFails {
    fn drop(&mut self) {
        crate::signal::pidfd_fail_hook::set(false);
    }
}

/// A `pidfd_open` that fails for lack of descriptors (not a kernel without pidfd) refuses the stop: nothing is
/// signalled through the weaker path of a re-checked pid.
#[cfg(target_os = "linux")]
#[test]
fn a_pidfd_that_cannot_be_opened_for_lack_of_descriptors_refuses_the_stop_and_signals_nothing() {
    let (_shell, target, member) =
        ShellFixture::spawn("", "wait\n").expect("start the group fixture");
    let inputs = Inputs {
        own: vec![agent_shell("first", target)],
        ..Inputs::default()
    };
    let result = {
        let _fails = PidfdFails::with(rustix::io::Errno::MFILE);
        stop(
            target,
            &Authority::Session("first".into()),
            &inputs,
            &test_registry(&inputs),
            &fast(),
        )
    };
    assert!(
        matches!(result, Err(StopError::Signal { .. })),
        "the stop must be refused: {result:?}"
    );
    assert!(
        crate::os::is_alive(target) && crate::os::is_alive(member),
        "something was signalled through the pid fallback"
    );
}

/// Only the errors that mean "no pidfd on this kernel" fall back to the checked pid; every other one refuses and
/// signals nothing, and a process that is gone is gone.
#[cfg(target_os = "linux")]
#[test]
fn only_a_kernel_without_pidfd_falls_back_to_the_checked_pid() {
    use rustix::io::Errno;
    let inputs = |target| Inputs {
        own: vec![agent_shell("first", target)],
        ..Inputs::default()
    };
    for errno in [
        Errno::MFILE,
        Errno::NFILE,
        Errno::PERM,
        Errno::NOMEM,
        Errno::ACCESS,
    ] {
        let (_shell, target, member) =
            ShellFixture::spawn("", "wait\n").expect("start the group fixture");
        let result = {
            let _fails = PidfdFails::with(errno);
            stop(
                target,
                &Authority::Session("first".into()),
                &inputs(target),
                &test_registry(&inputs(target)),
                &fast(),
            )
        };
        assert!(
            matches!(result, Err(StopError::Signal { .. })),
            "{errno}: {result:?}"
        );
        assert!(
            crate::os::is_alive(target) && crate::os::is_alive(member),
            "{errno}: something was signalled"
        );
    }
    // Gone: the target is reported as already gone and nothing is signalled.
    let (_shell, target, member) =
        ShellFixture::spawn("", "wait\n").expect("start the group fixture");
    let outcome = {
        let _fails = PidfdFails::with(Errno::SRCH);
        stop(
            target,
            &Authority::Session("first".into()),
            &inputs(target),
            &test_registry(&inputs(target)),
            &fast(),
        )
        .expect("a gone target is not an error")
    };
    assert!(outcome.already_gone && !outcome.gone, "{outcome:?}");
    assert!(
        crate::os::is_alive(target) && crate::os::is_alive(member),
        "nothing may be signalled"
    );
    // A kernel without pidfd_open: the stop goes on through the re-checked pid.
    let (_shell, target, member) =
        ShellFixture::spawn("", "wait\n").expect("start the group fixture");
    let outcome = {
        let _fails = PidfdFails::with(Errno::NOSYS);
        stop(
            target,
            &Authority::Session("first".into()),
            &inputs(target),
            &test_registry(&inputs(target)),
            &fast(),
        )
        .expect("the fallback stops it")
    };
    assert!(outcome.gone, "{outcome:?}");
    assert!(!crate::os::is_alive(target) && !crate::os::is_alive(member));
}

/// A target and a member that ignore TERM are ended by KILL through the same per-member handles.
#[test]
fn members_that_ignore_term_are_killed_one_by_one() {
    let (_shell, target, member) =
        ShellFixture::spawn("trap '' TERM", "wait\n").expect("start the TERM-ignoring group");
    let inputs = Inputs {
        own: vec![agent_shell("first", target)],
        ..Inputs::default()
    };
    let outcome = stop(
        target,
        &Authority::Session("first".into()),
        &inputs,
        &test_registry(&inputs),
        &fast(),
    )
    .expect("the stop");
    assert!(outcome.gone && outcome.escalated, "{outcome:?}");
    assert_eq!(outcome.members.len(), 2, "{outcome:?}");
    assert!(!crate::os::is_alive(target) && !crate::os::is_alive(member));
}

#[path = "stop_signal_tests/proven_now_tests.rs"]
mod proven_now_tests;
