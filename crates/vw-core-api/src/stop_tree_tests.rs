//! Stop races over an in-memory Vibe peer. Exercises real routing/gate and stale running snapshots without sleeps.
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A child held on a native card must receive its cancelled answer before the parent asks
/// Vibe to interrupt the family. Otherwise the interrupt can wait on that same held card.
#[tokio::test]
async fn parent_stop_settles_child_card_before_family_interrupt() {
    let core = crate::offline_core::start("parent-stop-child-card-order").await;
    let shared = &core.shared;
    let state = json!({"session":{"id":"parent","harness":"unified","createdAt":1,
        "bumpedAt":1,"status":{"type":"idle"}},"eventId":0,"turns":[],"history":[],
        "childSessions":[{"id":"child","status":{"type":"blocked"}}]});
    drop(shared.store.load(state, vw_session::LoadKind::New).unwrap());
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("parent", conn, (0, 1));
    let card = json!({"id":"child-card","sessionId":"child",
        "detail":{"kind":"approval","effect":{"toolName":"file_system.bash",
            "input":{"command":"pwd"}}}});
    shared
        .gate
        .register_callback(&json!({"callback":card}))
        .unwrap();
    shared.channels.note_callback("child", "child-card", 1);

    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let mut methods = Vec::new();
        for _ in 0..2 {
            let line = tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let method = request["method"].as_str().unwrap().to_owned();
            let result = match method.as_str() {
                "callback/result" => {
                    assert_eq!(request["params"]["sessionId"], "child");
                    assert_eq!(request["params"]["result"]["callbackId"], "child-card");
                    assert_eq!(
                        request["params"]["result"]["output"]["decision"]["type"],
                        "cancel_turn"
                    );
                    json!({})
                }
                "session/subagents/interrupt" => {
                    assert_eq!(request["params"]["sessionId"], "parent");
                    json!({"results":[{"sessionId":"child","outcome":"interrupted"}]})
                }
                other => panic!("unexpected request: {other}"),
            };
            methods.push(method);
            let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
        methods
    });
    crate::stop_tree::descendants(shared, "parent")
        .await
        .unwrap();
    assert_eq!(
        peer.await.unwrap(),
        ["callback/result", "session/subagents/interrupt"]
    );
    assert_eq!(shared.gate.open_callbacks().len(), 0);
    core.shutdown().await;
}

#[tokio::test]
async fn a_child_no_survives_the_parent_ending_before_interrupt() {
    for (code, message, already_stopped) in [
        ("conflict", "No active turn", true),
        ("conflict", "Another operation is running", false),
        ("stale_turn", "A different turn is active", false),
    ] {
        let core = crate::offline_core::start(&format!("no-race-{code}-{already_stopped}")).await;
        let shared = &core.shared;
        let state = json!({"session":{"id":"parent","harness":"unified","createdAt":1,
            "bumpedAt":1,"status":{"type":"running","activeTurnId":"old"}},"eventId":0,
            "turns":[{"id":"old","status":"in_progress"}],"history":[],
            "childSessions":[{"id":"child","status":{"type":"blocked"}}]});
        let _ = shared.store.load(state, vw_session::LoadKind::New).unwrap();
        let (client, server) = tokio::io::duplex(16384);
        let (read, write) = tokio::io::split(client);
        let conn =
            vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
        shared.channels.bind_test_peer("parent", conn, (0, 1));
        let peer = tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut lines = BufReader::new(read).lines();
            let interrupt: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(interrupt["method"], "turn/interrupt");
            assert_eq!(
                interrupt["params"],
                json!({"sessionId":"parent","expectedTurnId":"old"})
            );
            // The cached turn existed at the read, but Vibe has now settled it. The interrupt's reply,
            // rather than a timer, establishes the exact ordering that used to lose the child's No.
            let reply = json!({"jsonrpc":"2.0","id":interrupt["id"],"error":{"code":code,"message":message}});
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
            if already_stopped {
                let stop: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(stop["method"], "session/subagents/interrupt");
                let reply = json!({"jsonrpc":"2.0","id":stop["id"],"result":{"results":[]}});
                write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
            // This race fixture has no native lease. Answer the lease probe and explicit Stop so
            // their receipt protocol does not obscure whether the child's No was delivered.
            while let Some(line) = lines.next_line().await.unwrap() {
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str() {
                    Some("session/lease/subscribe") => json!({"held":[]}),
                    Some("session/stop") => json!({"closed":true}),
                    other => panic!("unexpected Stop fixture request: {other:?}"),
                };
                let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
                write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let delivered = std::sync::atomic::AtomicBool::new(false);
        let result = crate::ask::stop_with_no(shared, "child", async {
            delivered.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .await;
        if already_stopped {
            let error = result.expect_err("no native lease service can confirm the handoff");
            assert_eq!(error.code, crate::ErrorCode::ServerUnavailable);
            assert_eq!(
                error.message,
                "Vibe Work could not confirm that this chat's work has ended. Check the chat when it reconnects."
            );
        } else {
            assert!(result.is_err(), "{code}: {message}: {result:?}");
        }
        assert_eq!(
            delivered.load(std::sync::atomic::Ordering::SeqCst),
            already_stopped
        );
        core.shutdown().await;
        peer.abort();
    }
}

#[tokio::test]
async fn a_native_interrupt_reply_keeps_its_actual_fields() {
    let core = std::sync::Arc::new(crate::offline_core::start("stop-native-reply").await);
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"chat-a","harness":"unified","createdAt":1,"bumpedAt":1,
            "status":{"type":"running","activeTurnId":"turn-a"}},"eventId":0,
            "turns":[{"id":"turn-a","status":"in_progress"}],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("chat-a", conn, (0, 1));
    let caller = std::sync::Arc::clone(&core);
    let interrupt = tokio::spawn(async move {
        let params = json!({"sessionId":"chat-a","expectedTurnId":"turn-a"});
        caller
            .send_call(crate::dispatch_call::Sending {
                method: "turn/interrupt",
                params: &params,
                token: None,
                stop: None,
                opening: false,
                compaction: None,
                selected: None,
            })
            .await
    });
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();
    let line = tokio::time::timeout(std::time::Duration::from_secs(2), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["method"], "turn/interrupt");
    let actual = json!({"lastEventId":27,"accepted":false});
    let response = json!({"jsonrpc":"2.0","id":request["id"],"result":actual});
    write
        .write_all(format!("{response}\n").as_bytes())
        .await
        .unwrap();
    let reply = interrupt.await.unwrap().unwrap();
    assert_eq!(
        reply.result, actual,
        "the native answer must reach the caller"
    );
    core.shutdown().await;
}

#[path = "stop_tree_compaction_tests.rs"]
mod compaction;
