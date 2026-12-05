//! Stop races over an in-memory Vibe peer. Exercises real routing/gate and stale running snapshots without sleeps.
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[cfg(unix)]
#[path = "stop_tree/release_tests.rs"]
mod release_tests;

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
    let card = json!({"id":"child-card","callbackId":"child-card","sessionId":"child",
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
async fn child_no_reports_failed_delivery_and_unconfirmed_release() {
    failed_child_no("interrupted").await;
}

#[tokio::test]
async fn child_no_keeps_the_delivery_error_when_descendant_stop_is_unconfirmed() {
    failed_child_no("failed").await;
}

async fn failed_child_no(descendant_outcome: &'static str) {
    let core = crate::offline_core::start("no-without-release").await;
    let shared = &core.shared;
    let mut events = core.subscribe(None);
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"parent","status":{"type":"idle"}},"eventId":0,
                "turns":[],"history":[],
                "childSessions":[{"id":"child","status":{"type":"blocked"}}]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, server) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("parent", connection, (0, 1));
    shared
        .gate
        .register_callback(
            &json!({"callback":{"id":"child-card","callbackId":"child-card",
            "sessionId":"child","detail":{"kind":"approval","effect":{"toolName":"file_system.bash",
            "input":{"command":"pwd"}}}}}),
        )
        .unwrap();
    shared.channels.note_callback("child", "child-card", 1);
    let peer = tokio::spawn(serve_child_no_peer(server, descendant_outcome));
    let mut delivery = None;
    let error = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        crate::ask::stop_with_no(shared, "child", async {
            shared
                .gate
                .answer_callback(
                    "child",
                    "child-card",
                    json!({"type":"approval","decision":{"type":"cancel_turn"}}),
                )
                .await
                .map_err(|error| crate::CoreError::from_gate("callback/result", &error))
                .inspect_err(|error| delivery = Some(error.clone()))
        }),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(
        shared.channels.has_channel("parent"),
        descendant_outcome == "failed"
    );
    core.shutdown().await;
    drop(core);
    tokio::time::timeout(std::time::Duration::from_secs(3), peer)
        .await
        .expect("fixture channel closes")
        .unwrap();
    assert_eq!(Some(&error), delivery.as_ref());
    assert_eq!(error.server_code.as_deref(), Some("conflict"));
    let warnings: Vec<_> = std::iter::from_fn(|| events.try_next())
        .filter_map(|event| match event {
            crate::CoreEvent::Change {
                change:
                    crate::SessionChange::Notice {
                        session_id,
                        method,
                        params,
                    },
                generation,
            } if method == "warning" => Some((session_id, params, generation)),
            _ => None,
        })
        .collect();
    assert_eq!(
        warnings,
        [(
            Some("parent".to_owned()),
            json!({"warning":{"code":"session_release_unconfirmed","message":
                "Vibe Work could not confirm that this chat is released yet. Try again in a moment."}}),
            None,
        )],
        "answer failed and the native release was unconfirmed"
    );
}

async fn serve_child_no_peer(server: tokio::io::DuplexStream, descendant_outcome: &str) {
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();
    let callback: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(callback["method"], "callback/result");
    assert_eq!(callback["params"]["sessionId"], "child");
    assert_eq!(
        callback["params"]["result"]["output"]["decision"]["type"],
        "cancel_turn"
    );
    let refused = json!({"jsonrpc":"2.0","id":callback["id"],
        "error":{"code":"conflict","message":"No delivery failed."}});
    write
        .write_all(format!("{refused}\n").as_bytes())
        .await
        .unwrap();
    let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(request["method"], "session/subagents/interrupt");
    assert_eq!(request["params"]["sessionId"], "parent");
    let reply = json!({"jsonrpc":"2.0","id":request["id"],
        "result":{"results":[{"sessionId":"child","outcome":descendant_outcome}]}});
    write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    // The successful family interrupt closes this channel. An unsuccessful family
    // interrupt leaves it open until the test shuts down. Neither sends a lease receipt.
    assert_eq!(lines.next_line().await.unwrap(), None);
}

#[tokio::test]
async fn resuming_an_owned_child_is_refused_even_when_it_has_a_cached_channel() {
    let core = crate::offline_core::start("resume-child-cached-channel").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"parent","status":{"type":"idle"}},"eventId":0,
                "turns":[],"history":[],
                "childSessions":[{"id":"child","status":{"type":"idle"}}]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("child", connection, (0, 1));
    let result =
        crate::stop_tree::admit(shared, "session/resume", json!({"sessionId":"child"}), None).await;
    assert_eq!(
        result
            .expect_err("the cached channel must not admit a child resume")
            .code,
        crate::ErrorCode::Denied
    );
    drop(peer);
    core.shutdown().await;
}

#[tokio::test]
async fn resume_admission_accepts_the_first_producer_publication() {
    let core = crate::offline_core::start("resume-first-producer").await;
    let shared = &core.shared;
    let id = "chat";
    let method = "session/resume";
    load_resume_chat(shared, id);
    assert_eq!(shared.store.generation_guard().generation(), None);
    let admission = crate::stop_tree::ResumeAdmission::capture(shared, id);
    let _ = shared.store.advance_generation(1).unwrap();
    let result = admission.check(shared, method).await;
    core.shutdown().await;
    assert!(
        result.is_ok(),
        "first producer publication is not a Stop: {result:?}"
    );
}

#[tokio::test]
async fn resume_admission_rejects_a_producer_replacement_and_a_real_stop() {
    let core = crate::offline_core::start("resume-lost-authority").await;
    let shared = &core.shared;
    let id = "chat";
    let method = "session/resume";
    load_resume_chat(shared, id);
    let _ = shared.store.advance_generation(1).unwrap();
    let admission = crate::stop_tree::ResumeAdmission::capture(shared, id);
    let _ = shared.store.advance_generation(2).unwrap();
    let replaced = admission.check(shared, method).await.unwrap_err();
    assert_eq!(replaced.server_code.as_deref(), Some("stopped"));

    let admission = crate::stop_tree::ResumeAdmission::capture(shared, id);
    crate::stops::stopped(shared, id);
    let stopped = admission.check(shared, method).await.unwrap_err();
    assert_eq!(stopped.server_code.as_deref(), Some("stopped"));
    core.shutdown().await;
}

#[tokio::test]
async fn resume_admission_keeps_its_stop_ticket_across_a_deliberate_channel_refresh() {
    let core = crate::offline_core::start("resume-channel-refresh").await;
    let shared = &core.shared;
    let id = "chat";
    let method = "session/resume";
    load_resume_chat(shared, id);
    let _ = shared.store.advance_generation(1).unwrap();
    let earlier = crate::stop_tree::ResumeAdmission::capture(shared, id);

    let (client, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer(id, connection, (1, 1));
    let refreshed = crate::stop_tree::ResumeAdmission::capture(shared, id);
    assert!(earlier.check_epoch(shared, method).is_ok());
    assert!(earlier.check(shared, method).await.is_err());
    assert!(refreshed.check(shared, method).await.is_ok());

    crate::stops::stopped(shared, id);
    assert!(earlier.check_epoch(shared, method).is_err());
    assert!(refreshed.check(shared, method).await.is_err());
    drop(peer);
    core.shutdown().await;
}

#[tokio::test]
async fn detached_retry_accepts_retirement_then_pins_the_current_producer() {
    let core = crate::offline_core::start("resume-retry-retirement").await;
    let shared = &core.shared;
    let id = "chat";
    let method = "session/resume";
    load_resume_chat(shared, id);
    assert!(shared.stuck.mark(id));
    let _ = shared.store.advance_generation(1).unwrap();
    let mut retry = crate::stop_tree::ResumeAdmission::capture_retry(shared, id);
    let _ = shared.store.advance_generation(2).unwrap();
    let rechecked = retry.check(shared, method).await;
    assert!(
        rechecked.is_ok(),
        "detached retry after retirement: {rechecked:?}"
    );
    assert!(retry.during(shared, method, async { true }).await.unwrap());
    retry.pin_retry_producer(shared, method).unwrap();
    assert!(retry.check(shared, method).await.is_ok());

    let _ = shared.store.advance_generation(3).unwrap();
    let replaced = retry.check(shared, method).await.unwrap_err();
    assert_eq!(replaced.server_code.as_deref(), Some("stopped"));
    core.shutdown().await;
}

#[tokio::test]
async fn detached_retry_refuses_a_person_stop_or_an_unexpected_binding() {
    let core = crate::offline_core::start("resume-retry-lost-authority").await;
    let shared = &core.shared;
    let id = "chat";
    let method = "session/resume";
    load_resume_chat(shared, id);
    assert!(shared.stuck.mark(id));
    let _ = shared.store.advance_generation(1).unwrap();
    let mut retry = crate::stop_tree::ResumeAdmission::capture_retry(shared, id);
    crate::stops::stopped(shared, id);
    let stopped = retry.pin_retry_producer(shared, method).unwrap_err();
    assert_eq!(stopped.server_code.as_deref(), Some("stopped"));

    let mut retry = crate::stop_tree::ResumeAdmission::capture_retry(shared, id);
    let (client, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer(id, connection, (1, 1));
    let rebound = retry
        .during(shared, method, async {
            panic!("rebound Retry must not poll work")
        })
        .await
        .unwrap_err();
    assert_eq!(rebound.server_code.as_deref(), Some("stopped"));
    assert!(retry.pin_retry_producer(shared, method).is_err());
    let captured_with_binding = crate::stop_tree::ResumeAdmission::capture_retry(shared, id);
    let _ = shared.store.advance_generation(2).unwrap();
    assert!(captured_with_binding.check(shared, method).await.is_err());
    drop(peer);
    core.shutdown().await;
}

#[tokio::test]
async fn detached_retry_refuses_a_child_and_does_not_make_an_unstuck_chat_eligible() {
    let core = crate::offline_core::start("resume-retry-owned-child").await;
    let shared = &core.shared;
    let id = "child";
    let method = "session/resume";
    load_resume_chat(shared, id);
    let _ = shared.store.advance_generation(1).unwrap();
    let unstuck = crate::stop_tree::ResumeAdmission::capture_retry(shared, id);
    assert!(shared.stuck.mark(id));
    let _ = shared.store.advance_generation(2).unwrap();
    let replaced = unstuck.check(shared, method).await.unwrap_err();
    assert_eq!(replaced.server_code.as_deref(), Some("stopped"));

    let mut retry = crate::stop_tree::ResumeAdmission::capture_retry(shared, id);
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"parent","status":{"type":"idle"}},"eventId":0,
                "turns":[],"history":[],
                "childSessions":[{"id":id,"status":{"type":"idle"}}]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let owned = retry.pin_retry_producer(shared, method).unwrap_err();
    assert_eq!(owned.code, crate::ErrorCode::Denied);
    assert_eq!(owned.server_code, None);
    core.shutdown().await;
}

#[tokio::test]
async fn detached_retry_refuses_a_remapped_chat() {
    let core = crate::offline_core::start("resume-retry-remapped").await;
    let shared = &core.shared;
    let id = "chat";
    let method = "session/resume";
    load_resume_chat(shared, id);
    assert!(shared.stuck.mark(id));
    let mut retry = crate::stop_tree::ResumeAdmission::capture_retry(shared, id);
    shared.channels.imported_as(id, "other-chat");
    let remapped = retry.pin_retry_producer(shared, method).unwrap_err();
    assert_eq!(remapped.server_code.as_deref(), Some("stopped"));
    core.shutdown().await;
}

fn load_resume_chat(shared: &crate::core::Shared, id: &str) {
    let _ = shared
        .store
        .load(
            json!({"session":{"id":id,"status":{"type":"idle"}},"eventId":0,
                "turns":[],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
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
/// Native approval and family replies carry independent evidence. A failed shell proof wins
/// even when a different session provides a positive receipt.
#[tokio::test]
async fn family_stop_preserves_native_shell_evidence() {
    for (card_reply, family_reply, confirmed, uncertain) in [
        (
            json!({"result":{"accepted":true,"vwCommandStopped":true}}),
            json!({"result":{"results":[{"sessionId":"child","outcome":"notRunning"}]}}),
            true,
            false,
        ),
        (
            json!({"result":{"accepted":true}}),
            json!({"result":{"results":[{"sessionId":"child","outcome":"interrupted"}],
                "vwCommandStopped":true}}),
            true,
            false,
        ),
        (
            json!({"result":{"accepted":true}}),
            json!({"result":{"results":[{"sessionId":"child","outcome":"interrupted"}]}}),
            false,
            false,
        ),
        (
            json!({"error":{"code":"conflict","message":"The command's exit could not be confirmed.",
                "data":{"harnessCode":"shell_stop_unconfirmed"}}}),
            json!({"result":{"results":[{"sessionId":"child","outcome":"interrupted"}],
                "vwCommandStopped":true}}),
            false,
            true,
        ),
        (
            json!({"error":{"code":"conflict","message":"The command's exit could not be confirmed.",
                "data":{"harnessCode":"shell_stop_unconfirmed"}}}),
            json!({"result":{"results":[{"sessionId":"child","outcome":"failed"}]}}),
            false,
            true,
        ),
    ] {
        let core = crate::offline_core::start("family-native-shell-receipt").await;
        let shared = &core.shared;
        let _ = shared
            .store
            .load(
                json!({"session":{"id":"parent","status":{"type":"idle"}},
            "eventId":0,"turns":[],"history":[],
            "childSessions":[{"id":"child","status":{"type":"blocked"}}]}),
                vw_session::LoadKind::New,
            )
            .unwrap();
        let (client, server) = tokio::io::duplex(8192);
        let (read, write) = tokio::io::split(client);
        let conn =
            vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
        shared.channels.bind_test_peer("parent", conn, (0, 1));
        shared
            .gate
            .register_callback(&json!({"callback":{"id":"card","callbackId":"card",
            "sessionId":"child","detail":{"kind":"approval","effect":{"toolName":"file_system.bash",
            "input":{"command":"pwd"}}}}}))
            .unwrap();
        shared.channels.note_callback("child", "card", 1);
        let peer = tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server);
            let mut lines = BufReader::new(read).lines();
            for (method, session, mut response) in [
                ("callback/result", "child", card_reply),
                ("session/subagents/interrupt", "parent", family_reply),
            ] {
                let request: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(request["method"], method);
                assert_eq!(request["params"]["sessionId"], session);
                response["jsonrpc"] = json!("2.0");
                response["id"] = request["id"].clone();
                write
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            crate::stop_tree::descendants(shared, "parent"),
        )
        .await
        .unwrap();
        peer.await.unwrap();
        core.shutdown().await;
        if uncertain {
            assert_eq!(
                outcome.unwrap_err().server_code.as_deref(),
                Some("shell_stop_unconfirmed")
            );
        } else {
            assert_eq!(outcome.unwrap().stopped(), confirmed);
        }
    }
}

/// The exact child interrupt only accounts for cards in its original scope.
#[tokio::test]
async fn raw_child_stop_does_not_count_a_new_callback() {
    let core = crate::offline_core::start("child-stop-late-card").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"parent","status":{"type":"idle"}},
                "eventId":0,"turns":[],"history":[],
                "childSessions":[{"id":"child","status":{"type":"running"}}]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, server) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("parent", conn, (0, 1));
    let (finished, observed) = tokio::sync::oneshot::channel();
    let peer_shared = shared.clone();
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "turn/interrupt");
        assert_eq!(request["params"]["expectedTurnId"], "original");
        peer_shared
            .gate
            .register_callback(
                &json!({"callback":{"id":"later-card","callbackId":"later-card",
                "sessionId":"child","turnId":"later","detail":{"kind":"approval",
                "effect":{"toolName":"file_system.bash","input":{"command":"pwd"}}}}}),
            )
            .unwrap();
        peer_shared.channels.note_callback("child", "later-card", 1);
        let ack = json!({"jsonrpc":"2.0","id":request["id"],"result":{"accepted":true}});
        write
            .write_all(format!("{ack}\n").as_bytes())
            .await
            .unwrap();
        tokio::select! {
            _ = observed => false,
            line = lines.next_line() => {
                let request: Value = serde_json::from_str(&line.unwrap().unwrap()).unwrap();
                assert_eq!(request["method"], "callback/result");
                assert_eq!(request["params"]["result"]["callbackId"], "later-card");
                let ack = json!({"jsonrpc":"2.0","id":request["id"],
                    "result":{"accepted":true,"vwCommandStopped":true}});
                write.write_all(format!("{ack}\n").as_bytes()).await.unwrap();
                true
            }
        }
    });
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        crate::stop_tree::interrupt(
            shared,
            "turn/interrupt",
            &json!({"sessionId":"child","expectedTurnId":"original"}),
        ),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    let _ = finished.send(());
    let answered_new_card = peer.await.unwrap();
    let new_card_open = shared
        .gate
        .open_callbacks()
        .iter()
        .any(|card| card.id == "later-card");
    core.shutdown().await;
    assert_eq!(reply.result["accepted"], true);
    assert_eq!(reply.result.get("vwCommandStopped"), None);
    assert!(!answered_new_card);
    assert!(new_card_open);
}
