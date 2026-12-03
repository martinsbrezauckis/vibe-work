//! Barrier reproduction: a Stop worker and a simultaneous Resume must not claim the same queue.
use crate::Origin;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Notify;

#[expect(
    clippy::too_many_lines,
    reason = "Keep the barrier race and assertions together"
)]
async fn check_race(count: usize) {
    let core = crate::offline_core::start("queue-resume-return-race").await;
    let _ = core.shared.store.load(json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}), vw_session::LoadKind::New);
    let items: Vec<Value> = (0..count)
        .map(|i| json!({"id":format!("q{i}"),"entries":[]}))
        .collect();
    let remaining = Arc::new(Mutex::new(items.clone()));
    let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 90));
    let peer_remaining = remaining.clone();
    let peer_sent = sent.clone();
    let peer_entered = entered.clone();
    let peer_release = release.clone();
    let peer = tokio::spawn(async move {
        let (read, write) = tokio::io::split(server);
        let write = Arc::new(tokio::sync::Mutex::new(write));
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let id = message["id"].clone();
            let method = message["method"].as_str().unwrap_or_default();
            if method == "session/turn/queue/remove" {
                let writer = write.clone();
                let release = peer_release.clone();
                let remaining = peer_remaining.clone();
                let item = message["params"]["queueItemId"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                peer_entered.notify_one();
                tokio::spawn(async move {
                    release.notified().await;
                    remaining.lock().unwrap().retain(|v| v["id"] != item);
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
            } else {
                if method == "session/turn/queue/resume" {
                    peer_sent
                        .lock()
                        .unwrap()
                        .extend(peer_remaining.lock().unwrap().drain(..));
                }
                let result = if method == "session/turn/queue/read" {
                    json!({"queue":{"paused":true,"items":peer_remaining.lock().unwrap().clone()}})
                } else {
                    json!({})
                };
                write
                    .lock()
                    .await
                    .write_all(
                        format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":result}))
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        }
    });
    let mut events = core.subscribe(None);
    let shared = core.shared.clone();
    let worker = tokio::spawn(crate::queue_return::return_items(
        shared,
        "chat".into(),
        items.clone(),
    ));
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("return worker reached its first removal");
    let resume = tokio::time::timeout(
        Duration::from_secs(5),
        core.forward(
            Origin::Ui,
            "session/turn/queue/resume",
            json!({"sessionId":"chat"}),
            None,
        ),
    )
    .await
    .expect("Resume decision must not wait on the return RPC");
    // Release each removal in order, including any later items.
    for i in 0..count {
        if i > 0 {
            tokio::time::timeout(Duration::from_secs(5), entered.notified())
                .await
                .expect("next removal reached the barrier");
        }
        release.notify_one();
    }
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    let returned = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(crate::CoreEvent::QueueReturned { items, .. }) = events.next().await {
                break items;
            }
        }
    })
    .await
    .unwrap_or_default();
    let error = resume.expect_err("hand-back had already claimed the queue; Resume must not send");
    check_handback_outcome(&sent.lock().unwrap(), &returned, &error, count);
    core.shutdown().await;
    peer.abort();
}

fn check_handback_outcome(
    sent: &[Value],
    returned: &[Value],
    error: &crate::CoreError,
    count: usize,
) {
    for item in sent {
        assert!(
            !returned.contains(item),
            "same queued item was both sent and returned: {item}"
        );
    }
    assert_eq!(
        error.message,
        "These queued messages are being returned to the message box, so they were not resumed."
    );
    assert!(
        sent.is_empty(),
        "Resume was never sent while hand-back owned the chat"
    );
    assert_eq!(returned.len(), count);
}

#[tokio::test]
async fn resume_cannot_race_an_in_flight_stop_return() {
    check_race(1).await;
    check_race(3).await;
}

#[expect(
    clippy::too_many_lines,
    reason = "Keep the barrier race and assertions together"
)]
async fn check_resume_first(count: usize) {
    let core = crate::offline_core::start("queue-resume-first-race").await;
    let _ = core.shared.store.load(json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}), vw_session::LoadKind::New);
    let items: Vec<Value> = (0..count)
        .map(|i| json!({"id":format!("q{i}"),"entries":[]}))
        .collect();
    let remaining = Arc::new(Mutex::new(items.clone()));
    let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
    let removals = Arc::new(Mutex::new(0usize));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 91));
    let peer_remaining = remaining.clone();
    let peer_sent = sent.clone();
    let peer_removals = removals.clone();
    let peer_entered = entered.clone();
    let peer_release = release.clone();
    let peer = tokio::spawn(async move {
        let (read, write) = tokio::io::split(server);
        let write = Arc::new(tokio::sync::Mutex::new(write));
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let id = message["id"].clone();
            match message["method"].as_str().unwrap_or_default() {
                "session/turn/queue/resume" => {
                    let writer = write.clone();
                    let release = peer_release.clone();
                    let remaining = peer_remaining.clone();
                    let sent = peer_sent.clone();
                    peer_entered.notify_one();
                    tokio::spawn(async move {
                        release.notified().await;
                        sent.lock()
                            .unwrap()
                            .extend(remaining.lock().unwrap().drain(..));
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
                }
                "session/turn/queue/remove" => {
                    *peer_removals.lock().unwrap() += 1;
                    let item = message["params"]["queueItemId"].as_str().unwrap();
                    peer_remaining.lock().unwrap().retain(|v| v["id"] != item);
                    write
                        .lock()
                        .await
                        .write_all(
                            format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":{}}))
                                .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
                _ => {
                    write
                        .lock()
                        .await
                        .write_all(
                            format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":{}}))
                                .as_bytes(),
                        )
                        .await
                        .unwrap();
                }
            }
        }
    });
    let mut events = core.subscribe(None);
    let caller = core.clone();
    let resume = tokio::spawn(async move {
        caller
            .forward(
                Origin::Ui,
                "session/turn/queue/resume",
                json!({"sessionId":"chat"}),
                None,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("resume reached the peer");
    let worker = tokio::spawn(crate::queue_return::return_items(
        core.shared.clone(),
        "chat".into(),
        items,
    ));
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    release.notify_one();
    assert!(resume.await.unwrap().is_ok());
    assert_eq!(
        *removals.lock().unwrap(),
        0,
        "Resume had claimed the queue before hand-back"
    );
    assert_eq!(sent.lock().unwrap().len(), count);
    let returned = tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            if let Some(crate::CoreEvent::QueueReturned { items, .. }) = events.next().await {
                break items;
            }
        }
    })
    .await
    .unwrap_or_default();
    assert!(
        returned.is_empty(),
        "Resume winner must not hand sent items back"
    );
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn stop_return_loses_when_resume_claims_first() {
    check_resume_first(1).await;
    check_resume_first(3).await;
}

#[tokio::test]
async fn delayed_old_handback_cannot_return_a_resumed_item_after_a_later_stop() {
    let core = crate::offline_core::start("queue-deferred-handback").await;
    let _ = core.shared.store.load(json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}), vw_session::LoadKind::New);
    let old = vec![
        json!({"id":"q0","entries":[]}),
        json!({"id":"q1","entries":[]}),
    ];
    let remaining = Arc::new(Mutex::new(old.clone()));
    let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
    let removed = Arc::new(Mutex::new(Vec::<String>::new()));
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 97));
    let (peer_remaining, peer_sent, peer_removed) =
        (remaining.clone(), sent.clone(), removed.clone());
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let mut paused = true;
        while let Ok(Some(line)) = lines.next_line().await {
            let msg: Value = serde_json::from_str(&line).unwrap();
            let id = msg["id"].clone();
            let method = msg["method"].as_str().unwrap_or_default();
            if method == "session/turn/queue/resume" {
                paused = false;
                peer_sent
                    .lock()
                    .unwrap()
                    .push(peer_remaining.lock().unwrap().remove(0));
            } else if method == "fixture/stop" {
                paused = true;
            } else if method == "session/turn/queue/remove" {
                let item = msg["params"]["queueItemId"].as_str().unwrap().to_owned();
                peer_removed.lock().unwrap().push(item.clone());
                peer_remaining.lock().unwrap().retain(|v| v["id"] != item);
            }
            let result = if method == "session/turn/queue/read" {
                json!({"queue":{"paused":paused,"items":peer_remaining.lock().unwrap().clone()}})
            } else {
                json!({})
            };
            write
                .write_all(
                    format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":result})).as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let mut events = core.subscribe(None);
    // Worker A is created for the old snapshot, then held before it can take the claim.
    let worker_a = crate::queue_return::return_items(core.shared.clone(), "chat".into(), old);
    core.forward(
        Origin::Ui,
        "session/turn/queue/resume",
        json!({"sessionId":"chat"}),
        None,
    )
    .await
    .unwrap();
    core.shared
        .channels
        .request("fixture/stop", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    crate::queue_return::return_items(
        core.shared.clone(),
        "chat".into(),
        vec![json!({"id":"q1","entries":[]})],
    )
    .await;
    worker_a.await;
    // A fresh claim must not remove an item absent from the authoritative read either.
    crate::queue_return::return_items(
        core.shared.clone(),
        "chat".into(),
        vec![json!({"id":"q0","entries":[]})],
    )
    .await;
    assert_eq!(*sent.lock().unwrap(), vec![json!({"id":"q0","entries":[]})]);
    assert_eq!(
        *removed.lock().unwrap(),
        vec!["q1"],
        "the stale worker must never remove q0"
    );
    let mut returned = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(100), events.next()).await
    {
        if let crate::CoreEvent::QueueReturned { items, .. } = event {
            returned.extend(items);
        }
    }
    assert_eq!(
        returned,
        vec![json!({"id":"q1","entries":[]})],
        "sent q0 must never be returned"
    );
    core.shutdown().await;
    peer.abort();
}

async fn check_lost_resume_reply(delivered: bool, fail_recovery_read: bool) {
    let core = crate::offline_core::start("queue-resume-timeout-recovery").await;
    let _ = core.shared.store.load(json!({"session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},"entries":[],"turns":[]}), vw_session::LoadKind::New);
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let config = vw_rpc::ConnectionConfig {
        default_timeout: Duration::from_millis(200),
        ..Default::default()
    };
    let conn = vw_rpc::ConnectionBuilder::new(config).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 98));
    let resumes = Arc::new(Mutex::new(0usize));
    let peer_resumes = resumes.clone();
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let mut paused = true;
        let mut reads = 0;
        while let Ok(Some(line)) = lines.next_line().await {
            let msg: Value = serde_json::from_str(&line).unwrap();
            let id = msg["id"].clone();
            let method = msg["method"].as_str().unwrap_or_default();
            if method == "session/turn/queue/read" {
                reads += 1;
                if fail_recovery_read && reads == 1 {
                    continue;
                }
            }
            if method == "session/turn/queue/resume" {
                let first = {
                    let mut count = peer_resumes.lock().unwrap();
                    *count += 1;
                    *count == 1
                };
                if delivered || !first {
                    paused = false;
                }
                if first {
                    continue;
                } // reply lost, with or without delivery
            } else if method == "fixture/stop" {
                paused = true;
            }
            let result = if method == "session/turn/queue/read" {
                json!({"queue":{"paused":paused,"items":[{"id":"q1","entries":[]}]}})
            } else {
                json!({})
            };
            write
                .write_all(
                    format!("{}\n", json!({"jsonrpc":"2.0","id":id,"result":result})).as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let first = core
        .forward(
            Origin::Ui,
            "session/turn/queue/resume",
            json!({"sessionId":"chat"}),
            None,
        )
        .await;
    assert!(first.is_err(), "reply was lost");
    // This ordered read settles delivery whether the queue is paused or unpaused.
    let read = core
        .forward(
            Origin::Ui,
            "session/turn/queue/read",
            json!({"sessionId":"chat"}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(read.result["queue"]["paused"], !delivered);
    assert_eq!(*resumes.lock().unwrap(), 1, "recovery must not auto-send");
    core.shared
        .channels
        .request("fixture/stop", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    let next = core
        .forward(
            Origin::Ui,
            "session/turn/queue/resume",
            json!({"sessionId":"chat"}),
            None,
        )
        .await;
    assert!(
        next.is_ok(),
        "a later explicit Resume must not remain blocked: {next:?}"
    );
    assert_eq!(*resumes.lock().unwrap(), 2);
    core.shutdown().await;
    peer.abort();
}

#[tokio::test]
async fn lost_resume_reply_can_recover_without_automatically_resuming_again() {
    check_lost_resume_reply(true, false).await;
    check_lost_resume_reply(false, false).await;
}

#[tokio::test]
async fn later_explicit_read_recovers_when_first_recovery_read_times_out() {
    check_lost_resume_reply(false, true).await;
}
