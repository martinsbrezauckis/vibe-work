//! A pre-reply notification pair must not confirm an abandon attempt.
use crate::Origin;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "Keep the peer ordering barrier and assertions together"
)]
async fn older_pause_pair_before_abandon_reply_cannot_unprotect_actual_pause() {
    use tokio::sync::Notify;
    let core = crate::offline_core::start("abandon-old-notifications").await;
    let _ = core.shared.store.load(json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}), vw_session::LoadKind::New);
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 96));
    let release = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let removals = Arc::new(Mutex::new(0usize));
    let (peer_release, peer_entered, peer_removals) =
        (release.clone(), entered.clone(), removals.clone());
    let peer = tokio::spawn(async move {
        let (read, write) = tokio::io::split(server);
        let write = Arc::new(tokio::sync::Mutex::new(write));
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let msg: Value = serde_json::from_str(&line).unwrap();
            let id = msg["id"].clone();
            let method = msg["method"].as_str().unwrap_or_default();
            if method == "session/turn/queue/edit/abandon" {
                let writer = write.clone();
                let release = peer_release.clone();
                let entered = peer_entered.clone();
                tokio::spawn(async move {
                    let old_pause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":1,"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}}});
                    let old_unpause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":2,"queue":{"paused":false,"items":[{"id":"q1","entries":[]}]}}});
                    writer
                        .lock()
                        .await
                        .write_all(format!("{old_pause}\n{old_unpause}\n").as_bytes())
                        .await
                        .unwrap();
                    entered.notify_one();
                    release.notified().await;
                    writer
                        .lock()
                        .await
                        .write_all(
                            format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":{}}))
                                .as_bytes(),
                        )
                        .await
                        .unwrap();
                });
                continue;
            }
            if method == "session/turn/queue/remove" {
                *peer_removals.lock().unwrap() += 1;
            }
            if method == "fixture/real-pause" {
                let pause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":3,"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}}});
                write
                    .lock()
                    .await
                    .write_all(format!("{pause}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let result = if method == "session/turn/queue/read" {
                json!({"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}})
            } else {
                json!({})
            };
            write
                .lock()
                .await
                .write_all(
                    format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":result})).as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let mut events = core.subscribe(None);
    let caller = core.clone();
    let abandon = tokio::spawn(async move {
        caller
            .forward(
                Origin::Ui,
                "session/turn/queue/edit/abandon",
                json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"}),
                None,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while core.shared.store.view("chat").unwrap().state["turnQueue"]["paused"] != false {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pump processed the older pause/unpause pair before the reply");
    release.notify_one();
    abandon.await.unwrap().unwrap();
    core.shared
        .channels
        .request("fixture/real-pause", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while core.shared.store.view("chat").unwrap().state["turnQueue"]["paused"] != true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        *removals.lock().unwrap(),
        0,
        "old notifications cannot release the pending abandon ticket"
    );
    let returned = tokio::time::timeout(Duration::from_millis(100), async {
        loop {
            if let Some(crate::CoreEvent::QueueReturned { .. }) = events.next().await {
                break;
            }
        }
    })
    .await;
    assert!(returned.is_err(), "abandon is not Stop");
    core.shutdown().await;
    peer.abort();
}
