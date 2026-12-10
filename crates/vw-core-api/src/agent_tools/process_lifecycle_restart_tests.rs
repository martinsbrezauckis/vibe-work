//! `process_restart` of a shell that has already exited. Without a job (Linux and macOS, and Windows when the job
//! could not be made) nothing proves that what the shell left running has ended, so a restart that finds the port
//! still held must not say the old process was stopped; with one (Windows, `process_lifecycle_job_tests.rs`) the
//! restart ends what the shell left. Uses the server-free core fixture; run by the core unit suite.
use super::{process_restart, process_stop, restart_launch};
use crate::agent_tools::launches::Launch;
use crate::feature_test_core::Fixture;
use serde_json::{Value, json};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use vw_procmon::{JobHandle, JobRef, OwnProcess, ProcessClass, ProcessGroup, ProcessRef};

#[derive(Debug)]
struct UnreadableJob;

impl JobHandle for UnreadableJob {
    fn members(&self) -> Option<Vec<u32>> {
        None
    }

    fn terminate(&self) -> std::io::Result<()> {
        panic!("an unreadable job must not be terminated")
    }
}

fn sleeper() -> Child {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("ping");
        command.args(["-n", "300", "127.0.0.1"]);
        command
    } else {
        let mut command = Command::new("sleep");
        command.arg("300");
        command
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own group, as the shell of `process_start` has: a stop must never reach the test's own group.
        command.process_group(0);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
}

/// Registers `process` as the shell of `process_start` for chat "s" (no job) with a launch holding the leased `port`,
/// and returns what the restart is called with.
fn restart_args(f: &Fixture, process: ProcessRef, port: u16) -> Value {
    restart_args_with_command(f, process, port, "echo restarted")
}

fn restart_args_with_command(f: &Fixture, process: ProcessRef, port: u16, command: &str) -> Value {
    let shared = &f.core.shared;
    let tools = shared.agent_tools.as_ref().unwrap();
    let _ = shared.procmon.registry().register(OwnProcess {
        session_id: Some("s".to_owned()),
        process,
        group: ProcessGroup::None,
        class: ProcessClass::Agent,
        label: crate::agent_tools::start::LABEL.to_owned(),
        keep_running: false,
    });
    tools.launches.insert(Launch {
        session_id: "s".to_owned(),
        process,
        executable: None,
        command: command.to_owned(),
        shell: None,
        cwd: f.root.join("chat"),
        port: Some(port),
        log: f.root.join("restart.log"),
        started_ms: 1,
    });
    let launch = restart_launch(shared, tools, "s", &json!({"pid": process.pid})).unwrap();
    json!({"pid": process.pid, "_vwRestart": launch})
}

#[tokio::test]
async fn an_exited_shell_restarts_on_its_original_free_port_after_a_scan() {
    let f = Fixture::new().await;
    f.load("s", &f.root.join("chat"), &[], false);
    let shared = &f.core.shared;
    let _ = shared.procmon.lease("s").unwrap();
    // Other parallel core tests bind the first default lease. Use a free high port inside this fixture's range.
    let port = (28900..=28999)
        .rev()
        .find(|port| !vw_procmon::bind_refused(*port))
        .unwrap();
    assert!(shared.procmon.leases().adopt("s", port));
    let mut shell = sleeper();
    let process = vw_procmon::identity(shell.id()).unwrap();
    shared
        .procmon
        .leases()
        .reserve("s", Some(port), &|_| false)
        .unwrap()
        .record(process);
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 300"
    } else {
        "sleep 300"
    };
    let args = restart_args_with_command(&f, process, port, command);
    shell.kill().unwrap();
    shell.wait().unwrap();
    shared.procmon.scan().unwrap();
    assert_eq!(
        shared.procmon.leases().holder(port),
        None,
        "the scan released the original port"
    );
    let reply = restart(&f, &args);
    let replacement_pid = reply["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok());
    if let Some(pid) = replacement_pid {
        let _ = process_stop(
            shared,
            shared.agent_tools.as_ref().unwrap(),
            "s",
            &json!({"pid": pid}),
        );
    }
    f.finish().await;
    assert_eq!(reply["restartedFrom"], process.pid, "{reply}");
    assert_eq!(reply["port"], port, "{reply}");
}

#[test]
fn a_released_restart_port_is_refused_when_busy_or_held_by_another_chat() {
    let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let leases = vw_procmon::PortLeases::new(vw_procmon::LeaseConfig {
        first: port,
        last: port,
        per_session: 1,
    });
    leases.lease("s", &|_| false).unwrap();
    let mut shell = sleeper();
    let process = vw_procmon::identity(shell.id()).unwrap();
    leases
        .reserve("s", Some(port), &|_| false)
        .unwrap()
        .record(process);
    shell.kill().unwrap();
    shell.wait().unwrap();
    leases.reconcile_processes(|_| false);
    assert_eq!(leases.holder(port), None);
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    assert!(leases.reserve_restart("s", port, process).is_err());
    drop(listener);
    assert!(leases.adopt("t", port));
    assert!(leases.reserve_restart("s", port, process).is_err());
}

#[tokio::test]
async fn restart_starts_no_replacement_when_the_registered_job_cannot_be_read() {
    let f = Fixture::new().await;
    f.load("s", &f.root.join("chat"), &[], false);
    let shared = &f.core.shared;
    let port = shared.procmon.lease("s").unwrap()[0];
    let mut shell = sleeper();
    let process = vw_procmon::identity(shell.id()).unwrap();
    let args = restart_args_with_command(&f, process, port, "echo restarted");
    let _ = shared.procmon.registry().register_with_job(
        OwnProcess {
            session_id: Some("s".to_owned()),
            process,
            group: ProcessGroup::WindowsJob {
                name: "unreadable".to_owned(),
            },
            class: ProcessClass::Agent,
            label: crate::agent_tools::start::LABEL.to_owned(),
            keep_running: false,
        },
        JobRef::new(Arc::new(UnreadableJob)),
    );
    shell.kill().unwrap();
    shell.wait().unwrap();
    let (spawned, _received) = tokio::sync::oneshot::channel();
    let result = process_restart(
        shared,
        shared.agent_tools.as_ref().unwrap(),
        "s",
        &args,
        spawned,
    );
    assert!(
        result.is_err(),
        "an unreadable job allowed a replacement: {result:?}"
    );
    assert!(
        shared
            .agent_tools
            .as_ref()
            .unwrap()
            .launches
            .of(process)
            .is_some()
    );
    f.finish().await;
}

fn restart(f: &Fixture, args: &Value) -> Value {
    let shared = &f.core.shared;
    let (spawned, _received) = tokio::sync::oneshot::channel();
    process_restart(
        shared,
        shared.agent_tools.as_ref().unwrap(),
        "s",
        args,
        spawned,
    )
    .unwrap()
}

/// The leased port of chat "s", held by a program the exited shell may have left running.
fn held_port(f: &Fixture) -> (u16, TcpListener) {
    f.load("s", &f.root.join("chat"), &[], false);
    let port = f.core.shared.procmon.lease("s").unwrap()[0];
    (port, TcpListener::bind(("127.0.0.1", port)).unwrap())
}

const STOPPED_CLAIM: &str = "the old process was stopped";
const STILL_RUNNING: &str = "may still be running";

#[tokio::test]
async fn a_restart_of_an_exited_shell_without_a_job_never_says_the_old_process_was_stopped() {
    let f = Fixture::new().await;
    let (port, holder) = held_port(&f);
    let mut shell = sleeper();
    let process = vw_procmon::identity(shell.id()).unwrap();
    shell.kill().unwrap();
    shell.wait().unwrap();
    let args = restart_args(&f, process, port);
    let reply = restart(&f, &args);
    drop(holder);
    f.finish().await;
    assert_eq!(reply["restarted"], false, "{reply}");
    let (error, next) = (
        reply["restartError"].as_str().unwrap(),
        reply["nextStep"].as_str().unwrap(),
    );
    assert!(error.contains(&format!("restart port {port}")), "{reply}");
    assert!(!error.contains(STOPPED_CLAIM), "{reply}");
    assert!(error.contains(STILL_RUNNING), "{reply}");
    assert!(!next.contains("old process stopped"), "{reply}");
    assert!(next.contains(STILL_RUNNING), "{reply}");
}

/// The wording is not blanket: a shell that was running and was stopped by the restart still says so.
#[tokio::test]
async fn a_restart_that_stopped_a_running_shell_still_says_the_old_process_was_stopped() {
    let f = Fixture::new().await;
    let (port, holder) = held_port(&f);
    let mut shell = sleeper();
    let process = vw_procmon::identity(shell.id()).unwrap();
    let args = restart_args(&f, process, port);
    let reply = restart(&f, &args);
    let _ = shell.kill();
    let _ = shell.wait();
    drop(holder);
    f.finish().await;
    assert_eq!(reply["stopped"], true, "{reply}");
    let error = reply["restartError"].as_str().unwrap();
    assert!(error.contains(STOPPED_CLAIM), "{reply}");
    assert!(
        reply["nextStep"]
            .as_str()
            .unwrap()
            .contains("old process stopped"),
        "{reply}"
    );
}
