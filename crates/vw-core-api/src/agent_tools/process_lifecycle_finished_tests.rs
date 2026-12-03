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
