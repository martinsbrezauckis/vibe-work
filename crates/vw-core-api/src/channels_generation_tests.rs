//! A delayed gated turn reply keeps the generation of the channel that actually answered.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use vw_rpc::{ConnectionBuilder, ConnectionConfig};
use vw_session::LoadKind;

#[tokio::test]
async fn recovery_never_collects_the_new_generation_turn() {
    let core = crate::offline_core::start("generation-recovery-inventory").await;
    let store = &core.shared.store;
    let _ = store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    let _ = store.note_accepted_turn_from(2, "s", &json!({"id":"t2","status":"in_progress"}));
    let inventory = crate::recovery::in_progress_turns(&core.shared, vec!["s".into()], 2);
    assert_eq!(inventory, vec![("s".into(), Vec::<String>::new())]);
    assert_eq!(
        store.view("s").unwrap().state["turns"][1]["status"],
        "in_progress"
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "current_thread")]
async fn failed_request_after_admission_delivers_the_boundary_and_wakes_waiters() {
    use std::{future::Future, task::Poll};

    let core = crate::offline_core::start("generation-failed-request-boundary").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let t1 =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    for change in &t1.changes {
        crate::stops::observe_from(shared, change, Some(1), None);
    }
    let old = crate::stops::turn_generation(shared, "s", Some("t1"));
    let waiter_shared = shared.clone();
    let waiter = tokio::spawn(async move {
        crate::stops::until_ended(&waiter_shared, || {
            crate::stops::generation(&waiter_shared, "s") != old
        })
        .await;
    });
    tokio::task::yield_now().await;
    let (client, peer) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    shared.channels.bind(
        "s",
        ConnectionBuilder::new(ConnectionConfig::default()).start(read, write),
        (2, 2),
    );
    let params = json!({"sessionId":"s", "message":[{"type":"text","text":"hi"}]});
    let mut request = Box::pin(shared.channels.request_tagged("turn/start", params.clone()));
    std::future::poll_fn(|cx| {
        assert!(request.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    // No scheduler yield occurred after admission, so the pump has not processed its queue.
    assert!(crate::stops::still(shared, Some(old), "turn/start", &params).is_err());
    drop(peer);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), request)
            .await
            .unwrap()
            .is_err()
    );
    tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(crate::stops::test_live_turn(shared, "s"), None);
    core.shutdown().await;
}

#[tokio::test]
async fn delayed_old_reply_keeps_its_origin_through_the_gate() {
    let core = crate::offline_core::start("generation-gate-reply").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let params = json!({"sessionId":"s", "message":[{"type":"text","text":"hi"}]});
    let (client1, peer1) = tokio::io::duplex(4096);
    let (read1, write1) = tokio::io::split(client1);
    shared.channels.bind(
        "s",
        ConnectionBuilder::new(ConnectionConfig::default()).start(read1, write1),
        (1, 1),
    );
    let (arrived, wait_arrival) = tokio::sync::oneshot::channel();
    let (release, wait_release) = tokio::sync::oneshot::channel();
    let old_peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(peer1);
        let mut lines = BufReader::new(read).lines();
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "turn/start");
        arrived.send(()).unwrap();
        wait_release.await.unwrap();
        let result = json!({"jsonrpc":"2.0", "id":request["id"], "result":{"turn":{"id":"t1","status":"in_progress"}}});
        write
            .write_all(format!("{result}\n").as_bytes())
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_millis(40), lines.next_line()).await,
            Err(_) | Ok(Ok(None))
        ));
    });
    let old_shared = shared.clone();
    let old_params = params.clone();
    let old_call = tokio::spawn(async move {
        crate::turn_start::call(&old_shared, "turn/start", &old_params, None, None)
            .await
            .unwrap()
    });
    wait_arrival.await.unwrap();
    let (client2, peer2) = tokio::io::duplex(4096);
    let (read2, write2) = tokio::io::split(client2);
    shared.channels.bind(
        "s",
        ConnectionBuilder::new(ConnectionConfig::default()).start(read2, write2),
        (2, 2),
    );
    let new_peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(peer2);
        let mut lines = BufReader::new(read).lines();
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "turn/start");
        let result = json!({"jsonrpc":"2.0", "id":request["id"], "result":{"turn":{"id":"t2","status":"in_progress"}}});
        write
            .write_all(format!("{result}\n").as_bytes())
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_millis(40), lines.next_line()).await,
            Err(_) | Ok(Ok(None))
        ));
    });
    let live = crate::turn_start::call(shared, "turn/start", &params, None, None)
        .await
        .unwrap();
    assert_eq!(live.generation, Some(2));
    crate::sessions::observe_from(shared, "turn/start", &params, &live.result, live.generation)
        .await
        .unwrap();
    release.send(()).unwrap();
    let old = old_call.await.unwrap();
    assert_eq!(old.generation, Some(1));
    assert_eq!(
        crate::stops::test_live_turn(shared, "s").as_deref(),
        Some("t2")
    );
    assert!(
        crate::sessions::observe_from(shared, "turn/start", &params, &old.result, old.generation)
            .await
            .is_err()
    );
    let state = shared.store.view("s").unwrap().state;
    assert_eq!(state["session"]["status"]["activeTurnId"], "t2");
    assert!(
        !state["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|turn| turn["id"] == "t1" && turn["status"] == "in_progress")
    );
    old_peer.await.unwrap();
    new_peer.await.unwrap();
    core.shutdown().await;
}
