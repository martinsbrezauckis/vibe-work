//! Stop races and confirmation of the original owner's Vibe record.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;

async fn exits_before_monitor_snapshot(direct: bool) {
    let f = Fixture::new().await;
    load(&f, "first", &f.root.join("gone"), &[VIBE_ID]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    let (entered, paused) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    *f.core.shared.vibe_processes.stop_barrier.lock().unwrap() = Some((entered, resume));
    let core = f.core.clone();
    let stop = tokio::spawn(async move {
        if direct {
            core.forward(
                crate::Origin::DebugApi,
                "session/backgroundProcess/stop",
                json!({"sessionId":"first", "processId":VIBE_ID}),
                None,
            )
            .await
            .map(|_| ())
        } else {
            core.processes(
                crate::Origin::Ui,
                stop_request("first", &format!("vibe:{VIBE_ID}")),
            )
            .await
            .map(|_| ())
        }
    });
    paused.await.unwrap();
    process.kill().await.unwrap();
    process.wait().await.unwrap();
    f.core
        .shared
        .procmon
        .registry()
        .unregister_process(identity);
    release.send(()).unwrap();
    let result = stop.await.unwrap();
    let calls = fake.calls.lock().unwrap().clone();
    f.finish().await;
    assert!(
        calls.is_empty(),
        "no authority remains to send Vibe Stop: {calls:?}"
    );
    let error = result.expect_err("an already-gone target was not stopped by this caller");
    assert_eq!(error.code, crate::ErrorCode::NotFound);
    assert_eq!(
        error.message,
        "that process is not one of this chat's (it may have ended)"
    );
}

#[tokio::test]
async fn panel_exit_and_unregister_before_monitor_sends_no_stop() {
    exits_before_monitor_snapshot(false).await;
}

#[tokio::test]
async fn direct_exit_and_unregister_before_monitor_sends_no_stop() {
    exits_before_monitor_snapshot(true).await;
}

#[tokio::test]
async fn panel_uses_one_live_receipt_snapshot_for_all_visible_owners() {
    let f = Fixture::new().await;
    let work = f.root.join("snapshot");
    for session in ["first", "second", "third", "other"] {
        load(&f, session, &work, &[]);
    }
    let mut first = child();
    let mut second = child();
    let mut other = child();
    let first_id = vw_procmon::identity(first.id().unwrap()).unwrap();
    let second_id = vw_procmon::identity(second.id().unwrap()).unwrap();
    let other_id = vw_procmon::identity(other.id().unwrap()).unwrap();
    track(&f, "first", "a", first_id).await;
    track(&f, "second", "b", second_id).await;
    track(&f, "other", "c", other_id).await;
    f.core
        .shared
        .vibe_processes
        .link_predecessor("first", "second");
    f.core
        .shared
        .vibe_processes
        .link_predecessor("second", "third");
    let counter = &f.core.shared.vibe_processes.panel_snapshots;
    counter.store(0, std::sync::atomic::Ordering::SeqCst);
    let items = f.core.vibe_processes_for_test("third");
    let count = counter.load(std::sync::atomic::Ordering::SeqCst);
    for process in [&mut first, &mut second, &mut other] {
        process.kill().await.unwrap();
        process.wait().await.unwrap();
    }
    f.finish().await;
    assert!(items.iter().any(|item| item.pid == Some(first_id.pid)));
    assert!(items.iter().any(|item| item.pid == Some(second_id.pid)));
    assert!(!items.iter().any(|item| item.pid == Some(other_id.pid)));
    assert_eq!(
        count, 1,
        "each panel poll should collect one live-receipt snapshot"
    );
}

#[tokio::test]
async fn a_live_registered_ancestor_does_not_replace_the_exact_receipt_registration() {
    let f = Fixture::new().await;
    load(&f, "first", &f.root.join("exact"), &[VIBE_ID]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    let registry = f.core.shared.procmon.registry().clone();
    let parent = vw_procmon::identity(std::process::id()).unwrap();
    let parent_registration = registry.register(vw_procmon::OwnProcess {
        session_id: Some("first".into()),
        process: parent,
        group: vw_procmon::ProcessGroup::None,
        class: vw_procmon::ProcessClass::Agent,
        label: "fixture ancestor".into(),
        keep_running: false,
    });
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    let (entered, paused) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    *f.core.shared.vibe_processes.stop_barrier.lock().unwrap() = Some((entered, resume));
    let core = f.core.clone();
    let stop = tokio::spawn(async move {
        core.forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"first", "processId":VIBE_ID}),
            None,
        )
        .await
    });
    paused.await.unwrap();
    registry.unregister_process(identity);
    release.send(()).unwrap();
    let result = stop.await.unwrap();
    let alive = vw_procmon::is_alive(identity);
    let calls = fake.calls.lock().unwrap().clone();
    let _ = registry.unregister(parent_registration);
    if alive {
        process.kill().await.unwrap();
    }
    process.wait().await.unwrap();
    f.finish().await;
    assert!(
        result.is_err(),
        "ancestor attribution is not an exact receipt registration"
    );
    assert!(alive, "the process must not be signalled");
    assert!(
        calls.is_empty(),
        "no upstream Stop without the exact registration: {calls:?}"
    );
}
