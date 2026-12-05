//! Stop admission and truthful Vibe-record results for original-owner processes.
use super::*;

async fn stop_when_vibe_cannot_confirm(direct: bool) {
    let f = Fixture::new().await;
    let work = f.root.join("vibe-unavailable");
    load(&f, "first", &work, &[VIBE_ID]);
    let mut process = child();
    let pid = process
        .id()
        .unwrap_or_else(|| panic!("test child has no pid"));
    let identity =
        vw_procmon::identity(pid).unwrap_or_else(|| panic!("test child has no identity"));
    track(&f, "first", VIBE_ID, identity).await;
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    fake.failures.store(1, std::sync::atomic::Ordering::SeqCst);
    *f.core
        .shared
        .channels
        .test_transport
        .lock()
        .unwrap_or_else(|error| panic!("transport lock: {error}")) = Some(fake.clone());
    let error = if direct {
        f.core
            .forward(
                crate::Origin::DebugApi,
                "session/backgroundProcess/stop",
                json!({"sessionId":"first", "processId":VIBE_ID}),
                None,
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("expected an unconfirmed Vibe record"))
    } else {
        f.core
            .processes(
                crate::Origin::Ui,
                stop_request("first", &format!("vibe:{VIBE_ID}")),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("expected an unconfirmed Vibe record"))
    };
    assert!(
        error.message.contains("stopped") && error.message.contains("Vibe"),
        "{error:?}"
    );
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap_or_else(|error| panic!("test process wait timed out: {error}"))
        .unwrap_or_else(|error| panic!("test process wait failed: {error}"));
    assert!(!vw_procmon::is_alive(identity));
    assert_eq!(
        fake.calls
            .lock()
            .unwrap_or_else(|error| panic!("calls lock: {error}"))
            .len(),
        1
    );
    f.finish().await;
}

#[tokio::test]
async fn panel_truthfully_reports_when_vibe_cannot_confirm_an_already_stopped_process() {
    stop_when_vibe_cannot_confirm(false).await;
}

#[tokio::test]
async fn direct_truthfully_reports_when_vibe_cannot_confirm_an_already_stopped_process() {
    stop_when_vibe_cannot_confirm(true).await;
}

async fn stop_when_vibe_reports_running(direct: bool) {
    let f = Fixture::new().await;
    let work = f.root.join("vibe-still-running");
    load(&f, "first", &work, &[VIBE_ID]);
    let mut process = child();
    let pid = process
        .id()
        .unwrap_or_else(|| panic!("test child has no pid"));
    let identity =
        vw_procmon::identity(pid).unwrap_or_else(|| panic!("test child has no identity"));
    track(&f, "first", VIBE_ID, identity).await;
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    fake.stop_running
        .store(true, std::sync::atomic::Ordering::SeqCst);
    *f.core
        .shared
        .channels
        .test_transport
        .lock()
        .unwrap_or_else(|error| panic!("transport lock: {error}")) = Some(fake.clone());
    let error = if direct {
        f.core
            .forward(
                crate::Origin::DebugApi,
                "session/backgroundProcess/stop",
                json!({"sessionId":"first", "processId":VIBE_ID}),
                None,
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("expected an unconfirmed Vibe record"))
    } else {
        f.core
            .processes(
                crate::Origin::Ui,
                stop_request("first", &format!("vibe:{VIBE_ID}")),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("expected an unconfirmed Vibe record"))
    };
    assert!(
        error.message.contains("stopped") && error.message.contains("Vibe"),
        "{error:?}"
    );
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap_or_else(|error| panic!("test process wait timed out: {error}"))
        .unwrap_or_else(|error| panic!("test process wait failed: {error}"));
    assert!(!vw_procmon::is_alive(identity));
    f.finish().await;
}

#[tokio::test]
async fn panel_does_not_claim_vibe_confirmed_a_running_record() {
    stop_when_vibe_reports_running(false).await;
}

#[tokio::test]
async fn direct_does_not_claim_vibe_confirmed_a_running_record() {
    stop_when_vibe_reports_running(true).await;
}

async fn registry_change_at_signal_boundary(direct: bool) {
    let f = Fixture::new().await;
    let work = f.root.join("signal-boundary");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "other", &f.root.join("other"), &[]);
    let mut process = child();
    let pid = process
        .id()
        .unwrap_or_else(|| panic!("test child has no pid"));
    let identity =
        vw_procmon::identity(pid).unwrap_or_else(|| panic!("test child has no identity"));
    track(&f, "first", VIBE_ID, identity).await;
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core
        .shared
        .channels
        .test_transport
        .lock()
        .unwrap_or_else(|error| panic!("transport lock: {error}")) = Some(fake.clone());
    let (entered, paused) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    *f.core
        .shared
        .vibe_processes
        .stop_barrier
        .lock()
        .unwrap_or_else(|error| panic!("barrier lock: {error}")) = Some((entered, resume));
    let core = f.core.clone();
    let task = tokio::spawn(async move {
        if direct {
            core.forward(
                crate::Origin::DebugApi,
                "session/backgroundProcess/stop",
                json!({"sessionId":"first", "processId":VIBE_ID}),
                None,
            )
            .await
            .is_err()
        } else {
            core.processes(
                crate::Origin::Ui,
                stop_request("first", &format!("vibe:{VIBE_ID}")),
            )
            .await
            .is_err()
        }
    });
    paused
        .await
        .unwrap_or_else(|error| panic!("wait for signal boundary: {error}"));
    let _ = f.core.shared.procmon.registry().hand_off("first", "other");
    release
        .send(())
        .unwrap_or_else(|()| panic!("release signal boundary"));
    let refused = task
        .await
        .unwrap_or_else(|error| panic!("stop task: {error}"));
    assert!(
        fake.calls
            .lock()
            .unwrap_or_else(|error| panic!("calls lock: {error}"))
            .is_empty(),
        "changed owner must not be sent to Vibe"
    );
    assert!(refused, "changed owner must be refused");
    assert!(vw_procmon::is_alive(identity));
    process
        .kill()
        .await
        .unwrap_or_else(|error| panic!("kill test process: {error}"));
    process
        .wait()
        .await
        .unwrap_or_else(|error| panic!("wait for test process: {error}"));
    f.finish().await;
}

#[tokio::test]
async fn panel_rechecks_monitor_at_the_signal_boundary() {
    registry_change_at_signal_boundary(false).await;
}

#[tokio::test]
async fn direct_rechecks_monitor_at_the_signal_boundary() {
    registry_change_at_signal_boundary(true).await;
}

#[tokio::test]
async fn a_stale_running_state_without_a_live_receipt_is_unconfirmed() {
    let f = Fixture::new().await;
    let work = f.root.join("stale-state");
    load(&f, "first", &work, &[VIBE_ID]);
    let items = listed(f.core.session_panel("first").await.unwrap());
    let item = items
        .iter()
        .find(|p| p.id == format!("vibe:{VIBE_ID}"))
        .unwrap();
    assert_eq!(
        item.status, "unconfirmed",
        "saved state alone cannot prove a running process"
    );
    f.finish().await;
}

#[tokio::test]
async fn missing_receipt_never_sends_an_upstream_stop() {
    let f = Fixture::new().await;
    let work = f.root.join("missing-receipt");
    load(&f, "first", &work, &[VIBE_ID]);
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    let panel = f
        .core
        .processes(
            crate::Origin::Ui,
            stop_request("first", &format!("vibe:{VIBE_ID}")),
        )
        .await;
    let direct = f
        .core
        .forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"first", "processId":VIBE_ID}),
            None,
        )
        .await;
    assert!(panel.is_err() && direct.is_err());
    assert!(
        fake.calls.lock().unwrap().is_empty(),
        "a missing receipt must not be treated as authority"
    );
    f.finish().await;
}

#[tokio::test]
async fn verified_own_process_can_still_be_stopped() {
    let f = Fixture::new().await;
    let work = f.root.join("own-stop");
    load(&f, "first", &work, &[VIBE_ID]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    f.core
        .processes(
            crate::Origin::Ui,
            stop_request("first", &format!("vibe:{VIBE_ID}")),
        )
        .await
        .unwrap();
    assert_eq!(fake.calls.lock().unwrap().len(), 1);
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap()
        .unwrap();
    f.finish().await;
}

#[tokio::test]
async fn missing_monitor_ownership_cannot_send_an_upstream_stop() {
    let f = Fixture::new().await;
    let work = f.root.join("missing-ownership");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "other", &f.root.join("other"), &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    let _ = f.core.shared.procmon.registry().hand_off("first", "other");
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    let panel = f
        .core
        .processes(
            crate::Origin::Ui,
            stop_request("first", &format!("vibe:{VIBE_ID}")),
        )
        .await;
    let direct = f
        .core
        .forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"first", "processId":VIBE_ID}),
            None,
        )
        .await;
    assert!(panel.is_err() && direct.is_err());
    assert!(
        fake.calls.lock().unwrap().is_empty(),
        "monitor authority must precede upstream Stop"
    );
    assert!(vw_procmon::is_alive(identity));
    process.kill().await.unwrap();
    process.wait().await.unwrap();
    f.finish().await;
}

#[tokio::test]
async fn direct_stop_uses_only_the_exact_terminal_record_after_process_unavailable() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let f = Fixture::new().await;
    load(&f, "first", &f.root.join("direct-race"), &[VIBE_ID]);
    load(&f, "other", &f.root.join("other-race"), &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    let mut other = child();
    let other_identity = vw_procmon::identity(other.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    track(&f, "other", "other-process", other_identity).await;
    let (client, server) = tokio::io::duplex(16_384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    f.core.shared.channels.bind_test_peer("first", conn, (0, 1));
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let mut stop_calls = 0;
        loop {
            let line = tokio::time::timeout(Duration::from_secs(4), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            let id = &request["id"];
            let method = request["method"].as_str().unwrap();
            let response = match method {
                "session/backgroundProcess/output" => {
                    json!({"jsonrpc":"2.0","id":id,"result":{"availability":"unavailable","processId":VIBE_ID}})
                }
                "session/backgroundProcess/stop" => {
                    stop_calls += 1;
                    assert_eq!(
                        request["params"],
                        json!({"sessionId":"first","processId":VIBE_ID})
                    );
                    json!({"jsonrpc":"2.0","id":id,"error":{
                        "code":"internal_error",
                        "message":"Background process is not attached to this runtime",
                        "data":{"harnessCode":"process_unavailable","details":{"process_id":VIBE_ID}}
                    }})
                }
                "session/read" => {
                    assert_eq!(stop_calls, 1);
                    assert_eq!(request["params"]["sessionId"], "first");
                    json!({"jsonrpc":"2.0","id":id,"result":{"state":{
                        "session":{"id":"first"},
                        "backgroundProcesses":[{"processId":VIBE_ID,"status":"completed","exitCode":139}]
                    }}})
                }
                _ => panic!("unexpected direct Stop request: {method}"),
            };
            write
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            if method == "session/read" {
                break;
            }
        }
    });
    let result = f
        .core
        .forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"first","processId":VIBE_ID}),
            None,
        )
        .await;
    let stopped = !vw_procmon::is_alive(identity);
    let isolated = vw_procmon::is_alive(other_identity);
    let _ = process.wait().await;
    let _ = other.kill().await;
    peer.await.unwrap();
    f.finish().await;
    assert!(stopped && isolated);
    assert_eq!(
        result.unwrap().result,
        json!({"processId":VIBE_ID,"status":"completed","exitCode":139})
    );
}
