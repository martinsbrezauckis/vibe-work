//! Queue locks owned by this core are released on normal shutdown.
use crate::Origin;
use crate::refresh_notice_tests::attach_mock_channel;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn attach_failed_abandon_peer(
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
        let mut stopped = false;
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let method = message["method"].as_str().unwrap_or_default();
            calls.lock().unwrap().push(method.to_owned());
            if method == "fixture/ordinary-stop" {
                stopped = true;
                let paused = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":1,"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}}});
                write
                    .write_all(format!("{paused}\n").as_bytes())
                    .await
                    .unwrap();
            }
            if let Some(id) = message.get("id") {
                let reply = if method == "session/turn/queue/edit/abandon" {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"abandon unavailable"}})
                } else if method == "session/turn/queue/read" {
                    json!({"jsonrpc":"2.0","id":id,"result":{"queue":{"paused":stopped,"items":[{"id":"q1","entries":[]}]}}})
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

#[expect(
    clippy::too_many_lines,
    reason = "The peer models notification and reply ordering"
)]
fn attach_abandon_peer(
    core: &crate::Core,
    calls: Arc<Mutex<Vec<String>>>,
    kept: Arc<Mutex<bool>>,
) -> tokio::task::JoinHandle<()> {
    let _ = core.shared.store.load(
        json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}),
        vw_session::LoadKind::New,
    );
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 56));
    let peer_calls = calls;
    let peer_kept = kept;
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let mut early_terminal = false;
        let mut noop_abandon = false;
        let mut stopped = false;
        let mut delayed_pause = false;
        let mut resumed = false;
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let method = message["method"].as_str().unwrap_or_default();
            peer_calls.lock().unwrap().push(method.to_owned());
            if method == "fixture/arm-early-terminal" {
                early_terminal = true;
            }
            if method == "fixture/arm-noop-abandon" {
                noop_abandon = true;
            }
            if method == "fixture/arm-delayed-pause" {
                delayed_pause = true;
            }
            if method == "fixture/release-abandon-pause" || method == "fixture/stale-pause" {
                let pause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":1,"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}}});
                write
                    .write_all(format!("{pause}\n").as_bytes())
                    .await
                    .unwrap();
            }
            if method == "fixture/stale-unpause" {
                let unpause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":2,"queue":{"paused":false,"items":[{"id":"q1","entries":[]}]}}});
                write
                    .write_all(format!("{unpause}\n").as_bytes())
                    .await
                    .unwrap();
            }
            if method == "fixture/stale-stop" {
                stopped = true;
                let terminal = json!({"jsonrpc":"2.0","method":"turn/completed","params":{"sessionId":"chat","eventId":3,"turn":{"id":"turn2","status":"interrupted"}}});
                let pause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":4,"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}}});
                write
                    .write_all(format!("{terminal}\n{pause}\n").as_bytes())
                    .await
                    .unwrap();
            }
            if method == "fixture/noop-unpaused" {
                let update = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":1,"queue":{"paused":false,"items":[{"id":"q1","entries":[]}]}}});
                write
                    .write_all(format!("{update}\n").as_bytes())
                    .await
                    .unwrap();
            }
            if method == "fixture/noop-stop" {
                stopped = true;
                let terminal = json!({"jsonrpc":"2.0","method":"turn/completed","params":{"sessionId":"chat","eventId":2,"turn":{"id":"turn1","status":"interrupted"}}});
                let pause = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":3,"queue":{"paused":true,"items":[{"id":"q1","entries":[]}]}}});
                write
                    .write_all(format!("{terminal}\n{pause}\n").as_bytes())
                    .await
                    .unwrap();
            }
            if method == "session/turn/queue/edit/abandon" && !noop_abandon && !delayed_pause {
                if early_terminal {
                    let terminal = json!({"jsonrpc":"2.0","method":"turn/completed","params":{"sessionId":"chat","eventId":1,"turn":{"id":"turn1","status":"interrupted"}}});
                    write
                        .write_all(format!("{terminal}\n").as_bytes())
                        .await
                        .unwrap();
                }
                let event_id = if early_terminal { 2 } else { 1 };
                let notification = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":event_id,"queue":{"paused":true,"items":[{"id":"q1","entries":[{"role":"user","content":[{"type":"text","text":"Original"}]}]}]}}});
                write
                    .write_all(format!("{notification}\n").as_bytes())
                    .await
                    .unwrap();
            }
            if method == "fixture/stop" || method == "fixture/ordinary-stop" {
                let event_id = if method == "fixture/stop" { 2 } else { 1 };
                let notification = json!({"jsonrpc":"2.0","method":"turn/completed","params":{"sessionId":"chat","eventId":event_id,"turn":{"id":"turn1","status":"interrupted"}}});
                write
                    .write_all(format!("{notification}\n").as_bytes())
                    .await
                    .unwrap();
                if method == "fixture/ordinary-stop" {
                    let paused = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":2,"queue":{"paused":true,"items":[{"id":"q1","entries":[{"role":"user","content":[{"type":"text","text":"Original"}]}]}]}}});
                    write
                        .write_all(format!("{paused}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
            if method == "session/turn/queue/remove" {
                *peer_kept.lock().unwrap() = false;
            }
            if method == "session/turn/queue/resume" && early_terminal {
                resumed = true;
                let started = {
                    let mut kept = peer_kept.lock().unwrap();
                    let started = *kept;
                    *kept = false;
                    started
                };
                if started {
                    peer_calls
                        .lock()
                        .unwrap()
                        .push("fixture/turn-started:q1".to_owned());
                    let notification = json!({"jsonrpc":"2.0","method":"turn/queueUpdated","params":{"sessionId":"chat","eventId":3,"queue":{"paused":false,"items":[]}}});
                    write
                        .write_all(format!("{notification}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
            if let Some(id) = message.get("id") {
                let reply = if method == "session/turn/queue/edit/cancel" {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"cancel refused"}})
                } else if method == "session/turn/queue/read" {
                    let items = if *peer_kept.lock().unwrap() {
                        json!([{"id":"q1","entries":[]}])
                    } else {
                        json!([])
                    };
                    json!({"jsonrpc":"2.0","id":id,"result":{"queue":{"paused":(!noop_abandon || stopped) && !resumed,"items":items}}})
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

async fn abandon_pause_keeps_item_without_a_subscriber(shutdown: bool) {
    let name = if shutdown {
        "queue-edit-shutdown-pump"
    } else {
        "queue-edit-refusal-pump"
    };
    let core = crate::offline_core::start(name).await;
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let kept = Arc::new(Mutex::new(true));
    let peer = attach_abandon_peer(&core, calls.clone(), kept.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/start",
        params.clone(),
        None,
    )
    .await
    .unwrap();
    if shutdown {
        crate::queue_edit_locks::release_at_shutdown(&core.shared).await;
    } else {
        assert!(
            core.forward(Origin::Ui, "session/turn/queue/edit/cancel", params, None)
                .await
                .is_err()
        );
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if core.shared.store.view("chat").unwrap().state["turnQueue"]["paused"] == true {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the live pump observed the actual paused queue notification");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let methods = calls.lock().unwrap().clone();
    assert!(
        !methods
            .iter()
            .any(|method| method == "session/turn/queue/remove"),
        "{methods:?}"
    );
    if shutdown {
        assert!(
            !methods
                .iter()
                .any(|method| method == "session/turn/queue/edit/cancel"),
            "{methods:?}"
        );
    }
    assert!(
        *kept.lock().unwrap(),
        "the original queued item remains with Vibe"
    );
    // A real interrupted turn is still a Stop hand-back even when the queue was already paused.
    core.shared
        .channels
        .request("fixture/stop", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while *kept.lock().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a real Stop still returns the queued item");
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn noop_abandon_does_not_suppress_a_later_ordinary_stop() {
    let core = crate::offline_core::start("noop-abandon-later-stop").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::new(Mutex::new(true));
    let peer = attach_abandon_peer(&core, calls.clone(), kept.clone());
    for method in [
        "fixture/arm-noop-abandon",
        "session/turn/queue/edit/abandon",
        "fixture/noop-unpaused",
        "fixture/noop-stop",
    ] {
        let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"never-acquired"});
        if method.starts_with("fixture/") {
            core.shared.channels.request(method, params).await.unwrap();
        } else {
            core.forward(Origin::Ui, method, params, None)
                .await
                .unwrap();
        }
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while *kept.lock().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a no-op abandon cannot suppress an unrelated Stop hand-back");
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == "session/turn/queue/remove")
    );
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn paused_read_keeps_mark_until_delayed_abandon_pause() {
    let core = crate::offline_core::start("abandon-paused-read").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::new(Mutex::new(true));
    let peer = attach_abandon_peer(&core, calls.clone(), kept.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/start",
        params.clone(),
        None,
    )
    .await
    .unwrap();
    core.shared
        .channels
        .request("fixture/arm-delayed-pause", params.clone())
        .await
        .unwrap();
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/abandon",
        params.clone(),
        None,
    )
    .await
    .unwrap();
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == "session/turn/queue/read"),
        "paused state was read after abandon"
    );
    core.shared
        .channels
        .request("fixture/release-abandon-pause", params.clone())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while core.shared.store.view("chat").unwrap().state["turnQueue"]["paused"] != true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        *kept.lock().unwrap(),
        "a confirmed abandon pause stays queued"
    );
    core.shared
        .channels
        .request("fixture/stop", params)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while *kept.lock().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a later actual Stop still returns the queue");
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn stale_old_pause_after_unpaused_read_cannot_return_live_queue() {
    let core = crate::offline_core::start("abandon-stale-pause").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::new(Mutex::new(true));
    let peer = attach_abandon_peer(&core, calls, kept.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"never-acquired"});
    core.shared
        .channels
        .request("fixture/arm-noop-abandon", params.clone())
        .await
        .unwrap();
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/abandon",
        params.clone(),
        None,
    )
    .await
    .unwrap();
    core.shared
        .channels
        .request("fixture/stale-pause", params.clone())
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
    assert!(
        *kept.lock().unwrap(),
        "stale paused notification must not return a currently unpaused queue"
    );
    core.shared
        .channels
        .request("fixture/stale-unpause", params.clone())
        .await
        .unwrap();
    core.shared
        .channels
        .request("fixture/stale-stop", params)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while *kept.lock().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the later real Stop returns the queue");
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn definite_abandon_refusal_does_not_suppress_later_stop() {
    let core = crate::offline_core::start("abandon-refused-later-stop").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let peer = attach_failed_abandon_peer(&core, calls.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    assert!(
        core.forward(Origin::Ui, "session/turn/queue/edit/abandon", params, None)
            .await
            .is_err()
    );
    core.shared
        .channels
        .request("fixture/ordinary-stop", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !calls
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == "session/turn/queue/remove")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("definite refusal cannot suppress an unrelated Stop");
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn resume_after_an_early_terminal_releases_the_original_item_once() {
    let core = crate::offline_core::start("queue-early-terminal-resume").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::new(Mutex::new(true));
    let peer = attach_abandon_peer(&core, calls.clone(), kept.clone());
    let edit = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    core.forward(
        Origin::Ui,
        "session/turn/queue/edit/start",
        edit.clone(),
        None,
    )
    .await
    .unwrap();
    core.shared
        .channels
        .request("fixture/arm-early-terminal", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    core.forward(Origin::Ui, "session/turn/queue/edit/abandon", edit, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while core.shared.store.view("chat").unwrap().state["turnQueue"]["paused"] != true {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the pump must show the paused queue");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        *kept.lock().unwrap(),
        "no removal before the person resumes"
    );
    assert_eq!(
        core.shared.store.view("chat").unwrap().state["turnQueue"]["items"][0]["id"],
        "q1"
    );
    for _ in 0..2 {
        core.forward(
            Origin::Ui,
            "session/turn/queue/resume",
            json!({"sessionId":"chat"}),
            None,
        )
        .await
        .unwrap();
    }
    let methods = calls.lock().unwrap().clone();
    assert_eq!(
        methods
            .iter()
            .filter(|method| *method == "fixture/turn-started:q1")
            .count(),
        1
    );
    assert!(
        !methods
            .iter()
            .any(|method| method == "session/turn/queue/remove")
    );
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn ordinary_stop_still_returns_the_paused_queue_to_the_window() {
    let core = crate::offline_core::start("queue-ordinary-stop-pump").await;
    let mut events = core.subscribe(None);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::new(Mutex::new(true));
    let peer = attach_abandon_peer(&core, calls, kept.clone());
    core.shared
        .channels
        .request("fixture/ordinary-stop", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    let items = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(crate::CoreEvent::QueueReturned { items, .. }) = events.next().await {
                break items;
            }
        }
    })
    .await
    .expect("ordinary Stop hands the queue back");
    assert_eq!(items[0]["id"], "q1");
    assert!(!*kept.lock().unwrap());
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn shutdown_abandon_pause_keeps_the_original_item_without_a_subscriber() {
    abandon_pause_keeps_item_without_a_subscriber(true).await;
}

#[tokio::test]
async fn refused_cancel_abandon_pause_keeps_the_original_item_without_a_subscriber() {
    abandon_pause_keeps_item_without_a_subscriber(false).await;
}

#[tokio::test]
async fn queue_edit_lock_is_abandoned_on_shutdown() {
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
            "session/turn/queue/edit/abandon",
        ],
        "abandon preserves the item and pauses the queue"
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
async fn queue_edits_in_two_chats_are_each_abandoned_on_shutdown() {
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
                && method == "session/turn/queue/edit/abandon"),
            "{methods:?}"
        );
    }
    assert!(
        !methods
            .iter()
            .any(|(_, method)| method == "session/turn/queue/edit/cancel")
    );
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
async fn failed_shutdown_abandon_does_not_cancel_and_drain() {
    let core = crate::offline_core::start("queue-edit-failed-abandon").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let _peer = attach_failed_abandon_peer(&core, calls.clone());
    let params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    core.forward(Origin::Ui, "session/turn/queue/edit/start", params, None)
        .await
        .unwrap();
    core.shutdown().await;
    let methods = calls.lock().unwrap();
    assert!(
        methods
            .iter()
            .any(|method| method == "session/turn/queue/edit/abandon")
    );
    assert!(
        !methods
            .iter()
            .any(|method| method == "session/turn/queue/edit/cancel"),
        "{methods:?}"
    );
}

#[tokio::test]
async fn uncertain_start_is_abandoned_without_draining_on_shutdown() {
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
        methods
            .iter()
            .any(|(_, method)| method == "session/turn/queue/edit/abandon")
    );
    assert!(
        !methods
            .iter()
            .any(|(_, method)| method == "session/turn/queue/edit/cancel")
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
