//! Queue locks owned by this core are released on normal shutdown.
use crate::Origin;
use crate::refresh_notice_tests::attach_mock_channel;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn attach_failed_cancel_peer(
    core: &crate::Core,
    calls: Arc<Mutex<Vec<String>>>,
) -> tokio::task::JoinHandle<()> {
    let _ = core.shared.store.load(
        json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}),
        vw_session::LoadKind::New,
    );
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 46));
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let method = message["method"].as_str().unwrap_or_default();
            calls.lock().unwrap().push(method.to_owned());
            if let Some(id) = message.get("id") {
                let reply = if method == "session/turn/queue/edit/cancel" {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"cancel unavailable"}})
                } else {
                    json!({"jsonrpc":"2.0","id":id,"result":{}})
                };
                write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
    })
}

#[tokio::test]
async fn queue_edit_lock_is_cancelled_on_shutdown() {
    let core = crate::offline_core::start("queue-edit-shutdown").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _peer = attach_mock_channel(&core, "chat", 41, calls.clone());
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/start",
        json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"}),
        None,
    )
    .await
    .unwrap();
    core.shutdown().await;
    let methods = calls.lock().unwrap();
    let edit_calls: Vec<_> = methods
        .iter()
        .filter(|(_, method)| method.starts_with("session/turn/queue/edit/"))
        .map(|(_, method)| method.as_str())
        .collect();
    assert_eq!(
        edit_calls,
        [
            "session/turn/queue/edit/start",
            "session/turn/queue/edit/cancel",
        ],
        "cancel alone releases the held queue without returning its item"
    );
}

#[tokio::test]
async fn a_cancelled_edit_is_not_abandoned_again_on_shutdown() {
    let core = crate::offline_core::start("queue-edit-cancelled").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _peer = attach_mock_channel(&core, "chat", 42, calls.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/start",
        params.clone(),
        None,
    )
    .await
    .unwrap();
    core.forward(Origin::Ui, "session/turn/queue/edit/cancel", params, None)
        .await
        .unwrap();
    core.shutdown().await;
    let methods = calls.lock().unwrap();
    assert!(
        !methods
            .iter()
            .any(|(_, method)| method == "session/turn/queue/edit/abandon"),
        "{methods:?}"
    );
}

#[tokio::test]
async fn queue_edits_in_two_chats_are_each_cancelled_on_shutdown() {
    let core = crate::offline_core::start("queue-edit-two-chats").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _first = attach_mock_channel(&core, "chat-a", 43, calls.clone());
    let _second = attach_mock_channel(&core, "chat-b", 44, calls.clone());
    for session_id in ["chat-a", "chat-b"] {
        core.forward(
            Origin::Ui,
            "session/turn/queue/edit/start",
            json!({"sessionId":session_id,"queueItemId":"q1","editId":"e1"}),
            None,
        )
        .await
        .unwrap();
    }
    core.shutdown().await;
    let methods = calls.lock().unwrap();
    for session_id in ["chat-a", "chat-b"] {
        assert!(
            methods.iter().any(|(session, method)| session == session_id
                && method == "session/turn/queue/edit/cancel"),
            "{methods:?}"
        );
    }
}

#[tokio::test]
async fn in_flight_edit_cannot_hold_shutdown_cleanup_forever() {
    let core = crate::offline_core::start("queue-edit-bounded-shutdown").await;
    let in_flight = core
        .shared
        .queue_edits
        .enter("session/turn/queue/edit/start")
        .await
        .unwrap();
    let cleanup = crate::queue_edit_locks::release_at_shutdown(&core.shared);
    assert!(
        tokio::time::timeout(Duration::from_secs(6), cleanup)
            .await
            .is_ok()
    );
    drop(in_flight);
    core.shutdown().await;
}

#[tokio::test]
async fn failed_shutdown_cancel_does_not_abandon_a_possibly_active_item() {
    let core = crate::offline_core::start("queue-edit-failed-cancel").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _peer = attach_failed_cancel_peer(&core, calls.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    core.forward(Origin::Ui, "session/turn/queue/edit/start", params, None)
        .await
        .unwrap();
    core.shutdown().await;
    let methods = calls.lock().unwrap();
    assert!(
        methods
            .iter()
            .any(|method| method == "session/turn/queue/edit/cancel")
    );
    assert!(
        !methods
            .iter()
            .any(|method| method == "session/turn/queue/edit/abandon"),
        "{methods:?}"
    );
}

#[tokio::test]
async fn uncertain_start_does_not_pause_or_return_a_queued_item_on_shutdown() {
    let core = crate::offline_core::start("queue-edit-uncertain-start").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _peer = attach_mock_channel(&core, "chat", 47, calls.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    assert!(
        core.shared
            .queue_edits
            .before("session/turn/queue/edit/start", &params)
    );
    core.shutdown().await;
    let methods = calls.lock().unwrap();
    assert!(
        !methods
            .iter()
            .any(|(_, method)| method.starts_with("session/turn/queue/edit/")),
        "{methods:?}"
    );
}

#[tokio::test]
async fn reattached_editor_cancels_the_lock_owned_by_the_core() {
    let core = crate::offline_core::start("queue-edit-reattach").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _peer = attach_mock_channel(&core, "chat", 48, calls.clone());
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/start",
        json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"}),
        None,
    )
    .await
    .unwrap();
    let command: crate::Command = serde_json::from_value(
        json!({"type":"cancelOrphanedQueueEdit","sessionId":"chat","queueItemId":"q1"}),
    )
    .expect("reattach cancellation command");
    core.execute(Origin::Ui, command).await.unwrap();
    let methods = calls.lock().unwrap();
    assert!(
        methods
            .iter()
            .any(|(_, method)| method == "session/turn/queue/edit/cancel")
    );
    assert!(
        !methods
            .iter()
            .any(|(_, method)| method == "session/turn/queue/edit/abandon")
    );
}

#[tokio::test]
async fn reattach_does_not_guess_between_two_tracked_edit_ids() {
    let core = crate::offline_core::start("queue-edit-ambiguous").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _peer = attach_mock_channel(&core, "chat", 49, calls.clone());
    for id in ["first", "second"] {
        assert!(core.shared.queue_edits.before(
            "session/turn/queue/edit/start",
            &json!({"sessionId":"chat","queueItemId":"q1","editId":id})
        ));
    }
    let command: crate::Command = serde_json::from_value(
        json!({"type":"cancelOrphanedQueueEdit","sessionId":"chat","queueItemId":"q1"}),
    )
    .unwrap();
    assert!(core.execute(Origin::Ui, command).await.is_err());
    assert!(
        !calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, method)| method == "session/turn/queue/edit/cancel")
    );
}
