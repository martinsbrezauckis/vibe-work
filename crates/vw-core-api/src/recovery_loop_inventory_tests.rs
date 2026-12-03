//! An idle channel with an unanswered loop inventory stays open for a later check.
//! Exercises the fail-closed result shared by the idle reaper and loop safety review.
use serde_json::json;

use super::inventory_has_loops;

#[test]
fn an_unanswered_or_malformed_loop_list_keeps_the_live_channel() {
    assert!(inventory_has_loops(None));
    assert!(inventory_has_loops(Some(&serde_json::Value::Null)));
    assert!(inventory_has_loops(Some(&json!({"loops":null}))));
    assert!(!inventory_has_loops(Some(&json!({"loops":[]}))));
    assert!(inventory_has_loops(Some(&json!({"loops":[{"id":"one"}]}))));
}

#[tokio::test]
async fn detached_recovery_still_delivers_the_interrupted_turn_to_stops() {
    use std::time::Duration;
    let core = crate::offline_core::start("recovery-interrupted-observer").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let started =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    for change in &started.changes {
        crate::stops::observe_from(shared, change, Some(1), None);
    }
    assert_eq!(
        crate::stops::test_live_turn(shared, "s").as_deref(),
        Some("t1")
    );
    super::restore_detached(shared, vec![("s".to_owned(), vec!["t1".to_owned()])]);
    tokio::time::timeout(Duration::from_secs(10), async {
        while crate::stops::test_live_turn(shared, "s").is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the pump must observe the ordinary recovery interruption");
    assert_eq!(
        shared.store.view("s").unwrap().state["turns"][0]["status"],
        "interrupted"
    );
    core.shutdown().await;
}

fn chat_state(used: bool) -> serde_json::Value {
    json!({"session":{"id":"new-chat","harness":"unified","createdAt":1,
        "bumpedAt":2,"status":{"type":"idle"}},
        "eventId":i32::from(!used),"turns":if used {json!([{"id":"old","status":"completed"}])} else {json!([])},
        "history":[],"childSessions":[]})
}

async fn idle_peer(name: &str, become_empty: bool) -> (crate::Core, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let core = crate::offline_core::start(name).await;
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared
        .channels
        .bind_test_peer("new-chat", connection, (0, 1));
    let shared = core.shared.clone();
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "loops/list");
            if become_empty {
                let _ = shared
                    .store
                    .load(chat_state(false), vw_session::LoadKind::Replace)
                    .unwrap();
            }
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"loops":[]}});
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    (core, peer)
}

#[tokio::test]
async fn a_new_chat_without_its_first_snapshot_survives_idle_cleanup() {
    let (core, peer) = idle_peer("idle-before-first-snapshot", false).await;
    assert!(core.shared.store.view("new-chat").is_none());
    super::close_idle_session(core.shared.clone(), "new-chat".to_owned()).await;
    let retained = core.shared.channels.has_channel("new-chat");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        core.shared.channels.close("new-chat"),
    )
    .await
    .expect("test channel cleanup completes");
    core.shutdown().await;
    peer.await.unwrap();
    assert!(
        retained,
        "idle cleanup discarded a new chat before its first snapshot"
    );
}

#[tokio::test]
async fn a_chat_that_becomes_empty_during_inventory_survives_idle_cleanup() {
    let (core, peer) = idle_peer("idle-snapshot-changed", true).await;
    let _ = core
        .shared
        .store
        .load(chat_state(true), vw_session::LoadKind::New)
        .unwrap();
    super::close_idle_session(core.shared.clone(), "new-chat".to_owned()).await;
    let retained = core.shared.channels.has_channel("new-chat");
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        core.shared.channels.close("new-chat"),
    )
    .await
    .expect("test channel cleanup completes");
    core.shutdown().await;
    peer.await.unwrap();
    assert!(
        retained,
        "idle cleanup discarded a chat whose state changed during its RPC"
    );
}
