//! A target exiting after the scan but before pinning was not stopped by this caller.
use super::*;
use crate::registry::{OwnProcess, ProcessClass, ProcessGroup};
use std::os::unix::process::CommandExt;

#[test]
fn exit_between_authorized_snapshot_and_pin_is_already_gone() {
    let mut child = std::process::Command::new("sleep")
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
            child.wait().unwrap();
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
    let mut shell = std::process::Command::new("sh")
        .args(["-c", "sleep 600 & wait"])
        .process_group(0)
        .spawn()
        .unwrap();
    let target = crate::identity(shell.id()).unwrap();
    let member = loop {
        let snapshot = crate::os::snapshot().unwrap();
        if let Some(child) = snapshot
            .processes
            .values()
            .find(|p| p.ppid == Some(target.pid) && p.alive)
            .and_then(|p| crate::identity(p.pid))
        {
            break child;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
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
            shell.kill().unwrap();
            shell.wait().unwrap();
        },
    );
    let still_alive = crate::os::is_alive(member);
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(i32::try_from(member.pid).unwrap()),
        nix::sys::signal::Signal::SIGKILL,
    );
    let result = result.unwrap();
    assert!(still_alive, "this call sent no signal to the member");
    assert!(result.already_gone, "{result:?}");
    assert_eq!(result.remaining, vec![member.pid]);
    assert!(!result.gone);
}
