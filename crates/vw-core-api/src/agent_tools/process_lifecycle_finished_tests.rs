//! Regression tests for `process_lifecycle.rs`; uses the parent module and is called by Cargo tests.
use super::{FinishedHere, forget_finished, handoff_finished, remember_finished};
use std::collections::VecDeque;
use vw_procmon::{ProcessRef, StartToken};

#[tokio::test]
async fn an_unowned_live_process_is_refused_without_claiming_it_is_dead() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("ping");
        command.args(["-n", "30", "127.0.0.1"]);
        command
    } else {
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        command
    };
    let mut child = command.stdout(std::process::Stdio::null()).spawn().unwrap();
    let shared = &fixture.core.shared;
    let result = super::process_stop(
        shared,
        shared.agent_tools.as_ref().unwrap(),
        "unowned",
        &serde_json::json!({"pid":child.id()}),
    );
    let still_running = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    child.wait().unwrap();
    fixture.finish().await;
    let reason = result.unwrap_err();
    eprintln!("unowned live pid refusal: {reason}");
    assert!(still_running, "an unowned child must not be stopped");
    assert!(!reason.contains("not running"), "{reason}");
    assert!(reason.contains("not stopped"), "{reason}");
}

#[test]
fn a_stale_scan_does_not_finish_a_new_live_launch() {
    let process = vw_procmon::identity(std::process::id()).unwrap();
    let stale = vw_procmon::Snapshot {
        listeners: Vec::new(),
        processes: std::collections::BTreeMap::new(),
        me: vw_procmon::SelfInfo {
            pid: process.pid,
            pgid: None,
        },
        took: std::time::Duration::ZERO,
    };
    assert!(!super::ended(&stale, process));
}

fn entry(session: &str, pid: u32) -> FinishedHere {
    FinishedHere {
        session_id: session.to_owned(),
        process: ProcessRef {
            pid,
            start: StartToken(u64::from(pid)),
        },
        status: "stopped".to_owned(),
        command: "server".to_owned(),
        shell: "test".to_owned(),
        last_output: format!("output-{pid}"),
    }
}

#[test]
fn finished_output_keeps_newest_eight_per_session_and_separates_sessions() {
    let mut rows = VecDeque::new();
    remember_finished(&mut rows, entry("other", 99));
    for pid in 1..=10 {
        remember_finished(&mut rows, entry("mine", pid));
    }
    assert_eq!(rows.len(), 9);
    assert_eq!(rows.front().unwrap().process.pid, 99);
    assert_eq!(
        rows.iter()
            .filter(|s| s.session_id == "mine")
            .map(|s| s.process.pid)
            .collect::<Vec<_>>(),
        (3..=10).collect::<Vec<_>>()
    );
    remember_finished(&mut rows, entry("mine", 7));
    assert_eq!(rows.len(), 9);
    assert_eq!(rows.back().unwrap().last_output, "output-10");
    let mut repeated = entry("mine", 7);
    repeated.last_output.clear();
    remember_finished(&mut rows, repeated);
    assert_eq!(
        rows.iter()
            .find(|s| s.process.pid == 7)
            .unwrap()
            .last_output,
        "output-7"
    );
}

#[test]
fn finished_output_has_a_global_cap_across_sessions() {
    let mut rows = VecDeque::new();
    for pid in 1..=65 {
        remember_finished(&mut rows, entry(&format!("session-{pid}"), pid));
    }
    assert_eq!(rows.len(), 64);
    assert_eq!(rows.front().unwrap().process.pid, 2);
    assert_eq!(rows.back().unwrap().process.pid, 65);
}

#[test]
fn handoff_merges_and_caps_history_then_deletion_clears_only_its_session() {
    let mut rows = VecDeque::new();
    for pid in 1..=7 {
        remember_finished(&mut rows, entry("old", pid));
        remember_finished(&mut rows, entry("new", pid + 100));
    }
    remember_finished(&mut rows, entry("other", 999));
    handoff_finished(&mut rows, "old", "new");
    assert_eq!(rows.iter().filter(|s| s.session_id == "new").count(), 8);
    assert!(rows.iter().any(|s| s.session_id == "other"));
    forget_finished(&mut rows, "new");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.front().unwrap().session_id, "other");
}

#[test]
fn a_stop_says_what_is_still_running_and_a_finished_stop_is_unchanged() {
    let target = ProcessRef {
        pid: 4242,
        start: StartToken(4242),
    };
    let outcome = |gone: bool, remaining: Vec<u32>| vw_procmon::StopOutcome {
        target,
        already_gone: false,
        group: None,
        members: vec![4242, 4243, 4244],
        escalated: true,
        gone,
        remaining,
        ports: vec![28104],
        took_ms: 12,
    };
    // The named process survives: it is not "also stopped", the others that ended are.
    let survives = super::stop_reply(target, &outcome(false, vec![4242]), false);
    assert_eq!(survives["stopped"], false);
    assert_eq!(survives["stillRunning"], serde_json::json!([4242]));
    assert_eq!(survives["alsoStopped"], serde_json::json!([4243, 4244]));
    assert_eq!(
        survives["freedPorts"],
        serde_json::json!([]),
        "the pre-stop listener might still be running"
    );
    let sentence = survives["Outcome"].as_str().unwrap();
    assert!(
        sentence.starts_with("Process 4242 did not stop and is still running."),
        "{sentence}"
    );
    assert!(sentence.contains("processes_list"), "{sentence}");
    // The named process ended; a process of its group survived. The list is the whole group, so the sentence says
    // "in its group", never "it started", and a survivor is never listed as also stopped.
    let child = super::stop_reply(target, &outcome(false, vec![4243]), false);
    assert_eq!(child["stopped"], false);
    assert_eq!(child["stillRunning"], serde_json::json!([4243]));
    assert_eq!(child["alsoStopped"], serde_json::json!([4244]));
    assert_eq!(
        child["freedPorts"],
        serde_json::json!([]),
        "a surviving group member might own the listener"
    );
    let sentence = child["Outcome"].as_str().unwrap();
    assert!(
        sentence.starts_with(
            "Process 4242 is no longer running, but 1 other process in its group is still running (pid 4243)."
        ),
        "{sentence}"
    );
    assert!(!sentence.contains("it started"), "{sentence}");
    assert!(!sentence.contains("did not stop"), "{sentence}");
    let several = super::stop_reply(target, &outcome(false, vec![4243, 4244]), false);
    assert!(
        several["Outcome"].as_str().unwrap().starts_with(
            "Process 4242 is no longer running, but 2 other processes in its group are still running (pids 4243, 4244)."
        ),
        "{several}"
    );
    assert_eq!(several["alsoStopped"], serde_json::json!([]));
    // Everything it listed ended: the reply is the plain finished stop.
    let done = super::stop_reply(target, &outcome(true, Vec::new()), false);
    assert_eq!(done["stopped"], true);
    assert_eq!(done["alsoStopped"], serde_json::json!([4243, 4244]));
    assert!(done.get("Outcome").is_none(), "{done}");
}

/// A restart whose stop did not finish starts nothing and says so. The stop ran, so it is a result of its own (not
/// a refusal that says nothing was done), whichever process of the group is still running.
#[test]
fn a_restart_that_could_not_finish_its_stop_says_nothing_new_was_started() {
    let target = ProcessRef {
        pid: 4242,
        start: StartToken(4242),
    };
    let outcome = |remaining: Vec<u32>| vw_procmon::StopOutcome {
        target,
        already_gone: false,
        group: None,
        members: vec![4242, 4243],
        escalated: true,
        gone: false,
        remaining,
        ports: Vec::new(),
        took_ms: 12,
    };
    let survives = super::not_restarted(super::stop_reply(target, &outcome(vec![4242]), true));
    assert_eq!(survives["restarted"], false);
    assert_eq!(survives["stopped"], false);
    assert_eq!(survives["alsoStopped"], serde_json::json!([4243]));
    let sentence = survives["Outcome"].as_str().unwrap();
    assert!(
        sentence.starts_with(
            "Process 4242 did not stop and is still running. Nothing new was started."
        ),
        "{sentence}"
    );
    let others = super::not_restarted(super::stop_reply(target, &outcome(vec![4243]), true));
    assert_eq!(others["restarted"], false);
    assert_eq!(others["stillRunning"], serde_json::json!([4243]));
    assert_eq!(others["alsoStopped"], serde_json::json!([]));
    assert!(
        others["Outcome"]
            .as_str()
            .unwrap()
            .contains("in its group is still running (pid 4243). Nothing new was started."),
        "{others}"
    );
}

#[cfg(unix)]
mod exited_shell {
    use super::super::{process_stop, processes_list};
    use crate::agent_tools::StartedHere;
    use crate::agent_tools::launches::Launch;
    use crate::agent_tools::start::LABEL;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use vw_procmon::{OwnProcess, ProcessClass, ProcessGroup, ProcessRef, StartToken};

    /// Ends the programs a test leaves behind, also when an assertion fails first.
    struct Leftover(Vec<u32>);

    impl Drop for Leftover {
        fn drop(&mut self) {
            for pid in &self.0 {
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        }
    }

    /// A shell started like `process_start` does (a group of its own) that leaves `sleep` running (when `leave`)
    /// and exits only when told to. Returns the shell and the pid of its `sleep`.
    fn shell(leave: bool) -> (Child, Option<u32>) {
        let script = if leave {
            "sleep 120 </dev/null >/dev/null 2>&1 &\nprintf '%s\\n' \"$!\"\nread -r _"
        } else {
            "printf 'none\\n'\nread -r _"
        };
        let mut shell = Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(shell.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        (shell, line.trim().parse().ok())
    }

    /// Records the shell like `process_start` does: registered for the chat, with its launch record.
    fn record(f: &crate::feature_test_core::Fixture, session: &str, shell: ProcessRef) {
        let shared = &f.core.shared;
        let _ = shared.procmon.registry().register(OwnProcess {
            session_id: Some(session.to_owned()),
            process: shell,
            group: ProcessGroup::Unix { pgid: shell.pid },
            class: ProcessClass::Agent,
            label: LABEL.to_owned(),
            keep_running: false,
        });
        shared
            .agent_tools
            .as_ref()
            .unwrap()
            .launches
            .insert(Launch {
                session_id: session.to_owned(),
                process: shell,
                executable: None,
                command: "server &".to_owned(),
                shell: None,
                cwd: f.root.clone(),
                port: None,
                log: f.root.join("output.log"),
                started_ms: 1,
            });
    }

    fn release(shell: &mut Child) {
        writeln!(shell.stdin.take().unwrap()).unwrap();
        shell.wait().unwrap();
    }

    /// A finished T and its stale registration share a numeric PID with live N, which has a later start token.
    /// Stop must select N's current launch and signal N, rather than answer that T already exited.
    #[tokio::test]
    async fn live_launch_wins_over_finished_pid_and_stale_registration() {
        let f = crate::feature_test_core::Fixture::new().await;
        let shared = &f.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let (mut current, _) = shell(false);
        let live = vw_procmon::identity(current.id()).unwrap();
        let old = ProcessRef {
            pid: live.pid,
            start: StartToken(live.start.0 - 1),
        };
        let _ = shared.procmon.registry().register(OwnProcess {
            session_id: Some("s".to_owned()),
            process: old,
            group: ProcessGroup::Unix { pgid: old.pid },
            class: ProcessClass::Agent,
            label: LABEL.to_owned(),
            keep_running: false,
        });
        let mut finished = super::entry("s", old.pid);
        finished.process = old;
        tools.finished.lock().unwrap().push_back(finished);
        record(&f, "s", live);

        let result = process_stop(shared, tools, "s", &json!({"pid": live.pid}));
        let still_running = current.try_wait().unwrap().is_none();
        if still_running {
            let _ = current.kill();
        }
        let _ = current.wait();
        f.finish().await;
        let reply = result.unwrap();
        assert!(reply.get("alreadyExited").is_none(), "{reply}");
        assert!(!still_running, "the live launch was not stopped: {reply}");
    }

    /// Without an original witness the later live launch is refused, rather than described as the old exit.
    #[tokio::test]
    async fn unwitnessed_live_launch_is_not_masked_by_finished_pid() {
        let f = crate::feature_test_core::Fixture::new().await;
        let shared = &f.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let (mut current, _) = shell(false);
        let live = vw_procmon::identity(current.id()).unwrap();
        let old = ProcessRef {
            pid: live.pid,
            start: StartToken(live.start.0 - 1),
        };
        let mut finished = super::entry("s", old.pid);
        finished.process = old;
        tools.finished.lock().unwrap().push_back(finished);
        record(&f, "s", live);
        shared.procmon.registry().unregister_process(live);
        let _ = shared.procmon.registry().register_restored(OwnProcess {
            session_id: Some("s".to_owned()),
            process: live,
            group: ProcessGroup::Unix { pgid: live.pid },
            class: ProcessClass::Agent,
            label: LABEL.to_owned(),
            keep_running: false,
        });

        let result = process_stop(shared, tools, "s", &json!({"pid": live.pid}));
        let still_running = current.try_wait().unwrap().is_none();
        if still_running {
            let _ = current.kill();
        }
        let _ = current.wait();
        f.finish().await;
        assert!(still_running, "an unwitnessed launch was signalled");
        let reason = result.unwrap_err();
        assert!(reason.contains("not stopped"), "{reason}");
    }

    /// Stop on the pid of a shell that had exited never says "stopped" while something it left may still run: it
    /// says the shell had already exited, names what still runs in its group as not confirmed, and signals nothing,
    /// also after the process list dropped the shell, and for no other chat.
    #[tokio::test]
    async fn stop_of_an_exited_shells_pid_says_so_and_signals_nothing() {
        let f = crate::feature_test_core::Fixture::new().await;
        let shared = &f.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let (mut shell_child, sleep) = shell(true);
        let sleep = sleep.unwrap();
        let _guard = Leftover(vec![sleep]);
        let shell_pid = shell_child.id();
        record(&f, "s", vw_procmon::identity(shell_pid).unwrap());
        release(&mut shell_child);
        let first = process_stop(shared, tools, "s", &json!({"pid": shell_pid})).unwrap();
        assert_eq!(first["alreadyExited"], true, "{first}");
        assert_eq!(first["stopped"], false, "{first}");
        assert_eq!(first["stillRunning"], json!([sleep]), "{first}");
        assert_eq!(first["notConfirmed"][0]["pid"], sleep, "{first}");
        let outcome = first["Outcome"].as_str().unwrap();
        assert!(outcome.contains("had already exited"), "{outcome}");
        assert!(outcome.contains("cannot confirm"), "{outcome}");
        assert!(
            vw_procmon::identity(sleep).is_some(),
            "nothing may be signalled"
        );
        // After the process list dropped the shell the answer is the same.
        let _ = processes_list(shared, tools, "s").unwrap();
        let second = process_stop(shared, tools, "s", &json!({"pid": shell_pid})).unwrap();
        assert_eq!(second["stopped"], false, "{second}");
        assert_eq!(second["stillRunning"], json!([sleep]), "{second}");
        // Another chat learns nothing about it.
        let other = process_stop(shared, tools, "t", &json!({"pid": shell_pid}));
        assert!(other.is_err(), "{other:?}");
        assert!(vw_procmon::identity(sleep).is_some());
        f.finish().await;
    }

    /// An exited shell with nothing left behind is answered as a finished stop, as before.
    #[tokio::test]
    async fn stop_of_an_exited_shell_that_left_nothing_is_a_plain_answer() {
        let f = crate::feature_test_core::Fixture::new().await;
        let shared = &f.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let (mut shell_child, _) = shell(false);
        let shell_pid = shell_child.id();
        record(&f, "s", vw_procmon::identity(shell_pid).unwrap());
        release(&mut shell_child);
        let reply = process_stop(shared, tools, "s", &json!({"pid": shell_pid})).unwrap();
        f.finish().await;
        assert_eq!(reply["stopped"], true, "{reply}");
        assert_eq!(reply["alreadyExited"], true, "{reply}");
        assert_eq!(reply["stillRunning"], json!([]), "{reply}");
    }

    /// The reaper's completed wait is stronger than a PID/start-token read: a replacement can reuse both values.
    #[tokio::test]
    async fn reaped_shell_is_not_stopped_even_when_a_same_identity_row_is_live() {
        let f = crate::feature_test_core::Fixture::new().await;
        let shared = &f.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let (mut shell_child, _) = shell(false);
        let process = vw_procmon::identity(shell_child.id()).unwrap();
        record(&f, "s", process);
        tools.started.lock().unwrap().insert(
            process,
            StartedHere {
                session_id: "s".to_owned(),
                started: vw_agent_tools::spawn::Started {
                    pid: process.pid,
                    group: Some(process.pid),
                    exit: Arc::new(Mutex::new(Some(Some(0)))),
                    #[cfg(target_os = "linux")]
                    original_pidfd: None,
                    #[cfg(target_os = "macos")]
                    original_exit_queue: None,
                    broke_away: false,
                    job: None,
                    job_error: None,
                    start_token: None,
                    shell: "/bin/sh",
                },
                log: f.root.join("output.log"),
                command: "server &".to_owned(),
            },
        );
        let reply = process_stop(shared, tools, "s", &json!({"pid": process.pid}));
        let still_alive = shell_child.try_wait().unwrap().is_none();
        let _ = shell_child.kill();
        let _ = shell_child.wait();
        f.finish().await;
        assert!(
            still_alive,
            "the process-table row must not receive a signal"
        );
        assert_eq!(reply.unwrap()["alreadyExited"], true);
    }

    /// Listing after the reaper notice must drop the old registration before another Stop resolves the PID.
    #[tokio::test]
    async fn listing_a_reaped_shell_does_not_revive_its_registration() {
        let f = crate::feature_test_core::Fixture::new().await;
        let shared = &f.core.shared;
        let tools = shared.agent_tools.as_ref().unwrap();
        let (mut shell_child, _) = shell(false);
        let process = vw_procmon::identity(shell_child.id()).unwrap();
        record(&f, "s", process);
        tools.started.lock().unwrap().insert(
            process,
            StartedHere {
                session_id: "s".to_owned(),
                started: vw_agent_tools::spawn::Started {
                    pid: process.pid,
                    group: Some(process.pid),
                    exit: Arc::new(Mutex::new(Some(Some(0)))),
                    #[cfg(target_os = "linux")]
                    original_pidfd: None,
                    #[cfg(target_os = "macos")]
                    original_exit_queue: None,
                    broke_away: false,
                    job: None,
                    job_error: None,
                    start_token: None,
                    shell: "/bin/sh",
                },
                log: f.root.join("output.log"),
                command: "server &".to_owned(),
            },
        );
        let listed = processes_list(shared, tools, "s").unwrap();
        let reply = process_stop(shared, tools, "s", &json!({"pid": process.pid}));
        let still_alive = shell_child.try_wait().unwrap().is_none();
        let _ = shell_child.kill();
        let _ = shell_child.wait();
        f.finish().await;
        assert!(
            listed["processes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["status"] == "exited (code 0)"),
            "{listed}"
        );
        assert!(
            still_alive,
            "the process-table row must not receive a signal"
        );
        assert_eq!(reply.unwrap()["alreadyExited"], true);
    }
}
