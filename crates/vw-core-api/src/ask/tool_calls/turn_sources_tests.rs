//! A changed rule source must reach the attached runtime before the next turn, without restarting it.
use crate::{Core, Origin};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use vw_platform::sync::LockRecover;

#[derive(Default)]
struct Peer {
    calls: Mutex<Vec<(String, String)>>,
    reject: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    hold: std::sync::atomic::AtomicBool,
    cache_file: Mutex<Option<std::path::PathBuf>>,
    edit_file: Mutex<Option<std::path::PathBuf>>,
}
impl Peer {
    fn methods(&self, id: &str) -> Vec<String> {
        self.calls
            .lock_or_recover()
            .iter()
            .filter(|(sid, _)| sid == id)
            .map(|(_, method)| method.clone())
            .collect()
    }
}
fn attach(core: &Core, id: &str, peer: Arc<Peer>, channel: u64) {
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":id,"cwd":core.shared.default_cwd,
        "status":{"type":"idle"}},"entries":[],"turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared
        .channels
        .bind_test_peer(id, connection, (0, channel));
    let sid = id.to_owned();
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let request: Value = serde_json::from_str(&line).unwrap();
            let method = request["method"].as_str().unwrap();
            peer.calls
                .lock_or_recover()
                .push((sid.clone(), method.to_owned()));
            if method == "config/reload" {
                assert_eq!(
                    request["params"],
                    json!({"sessionId":sid,"reloadRuntime":true})
                );
                let count = peer.methods(&sid).len();
                if let Some(file) = peer.cache_file.lock_or_recover().as_ref() {
                    std::fs::write(
                        file,
                        format!("{{\"fixture\":{{\"stored_at\":{count},\"payload\":\"\"}}}}"),
                    )
                    .unwrap();
                }
                if let Some(file) = peer.edit_file.lock_or_recover().as_ref() {
                    std::fs::write(file, format!("# concurrent edit {count}\n")).unwrap();
                }
                if peer.hold.load(std::sync::atomic::Ordering::SeqCst) {
                    peer.entered.notify_one();
                    peer.release.notified().await;
                }
            }
            let body = if method == "config/reload"
                && peer.reject.load(std::sync::atomic::Ordering::SeqCst)
            {
                json!({"error":{"code":"invalid_params","message":"Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.","data":{"kind":"configuration"}}})
            } else {
                json!({"result":{}})
            };
            if let Some(id) = request.get("id") {
                let mut reply = body;
                reply["jsonrpc"] = json!("2.0");
                reply["id"] = id.clone();
                write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
    });
}
async fn rig_with_saved_chats(name: &str) -> (Core, Arc<Peer>, std::path::PathBuf) {
    let core = crate::offline_core::start_with(name, |config, dir| {
        config.agent_tools = Some(crate::AgentToolsConfig::new(
            dir.join("no-tool"),
            dir.join("tools"),
            None,
        ));
        config.connection_wait = std::time::Duration::from_secs(2);
    })
    .await;
    let file = core.shared.instructions.own_home.join("config.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "# initial\n").unwrap();
    let peer = Arc::new(Peer::default());
    attach(&core, "chat", peer.clone(), 1);
    attach(&core, "other", peer.clone(), 2);
    (core, peer, file)
}
async fn rig(name: &str) -> (Core, Arc<Peer>, std::path::PathBuf) {
    let fixture = rig_with_saved_chats(name).await;
    fixture.0.shared.plugin_refresh.created("chat");
    fixture.0.shared.plugin_refresh.created("other");
    fixture
}
async fn send(core: &Core, id: &str) -> Result<vw_gate::Reply, crate::CoreError> {
    core.forward(
        Origin::Ui,
        "turn/start",
        json!({"sessionId":id,"message":[{"type":"text","text":"hello"}]}),
        None,
    )
    .await
}
#[tokio::test]
async fn a_benign_source_change_reloads_before_work_but_unchanged_sends_do_not() {
    let (core, peer, file) = rig("turn-source-order").await;
    send(&core, "chat").await.unwrap();
    send(&core, "chat").await.unwrap();
    send(&core, "other").await.unwrap();
    assert!(!peer.methods("chat").iter().any(|m| m == "config/reload"));
    std::fs::write(file, "# changed benignly\n").unwrap();
    send(&core, "chat").await.unwrap();
    let calls = peer.methods("chat");
    assert_eq!(
        calls.iter().filter(|m| *m == "config/reload").count(),
        1,
        "{calls:?}"
    );
    assert!(
        calls.iter().position(|m| m == "config/reload").unwrap()
            < calls.iter().rposition(|m| m == "turn/start").unwrap()
    );
    assert!(!peer.methods("other").iter().any(|m| m == "config/reload"));
    send(&core, "chat").await.unwrap();
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "config/reload")
            .count(),
        1
    );
    core.shutdown().await;
}
#[tokio::test]
async fn invalid_reload_refuses_without_a_turn_and_retries_until_corrected() {
    use std::sync::atomic::Ordering::SeqCst;
    let (core, peer, file) = rig("turn-source-invalid").await;
    send(&core, "chat").await.unwrap();
    std::fs::write(&file, "[tools.bash]\npermission = \"sometimes\"\n").unwrap();
    peer.reject.store(true, SeqCst);
    for _ in 0..2 {
        let error = send(&core, "chat").await.unwrap_err();
        assert_eq!(
            error.message,
            format!(
                "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
                file.display()
            )
        );
    }
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        1
    );
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "config/reload")
            .count(),
        2
    );
    std::fs::write(file, "[tools.bash]\npermission = \"always\"\n").unwrap();
    peer.reject.store(false, SeqCst);
    send(&core, "chat").await.unwrap();
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        2
    );
    core.shutdown().await;
}
#[tokio::test]
async fn stop_during_reload_prevents_the_outbound_turn_and_later_send_works() {
    use std::sync::atomic::Ordering::SeqCst;
    let (core, peer, file) = rig("turn-source-stop").await;
    send(&core, "chat").await.unwrap();
    std::fs::write(file, "# changed\n").unwrap();
    peer.hold.store(true, SeqCst);
    let sending = send(&core, "chat");
    tokio::pin!(sending);
    tokio::select! {
        result = &mut sending => panic!("send passed held reload: {result:?}"),
        () = peer.entered.notified() => {}
    }
    crate::stops::stopped(&core.shared, "chat");
    peer.hold.store(false, SeqCst);
    peer.release.notify_one();
    assert!(sending.await.is_err());
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        1
    );
    send(&core, "other").await.unwrap();
    send(&core, "chat").await.unwrap();
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        2
    );
    core.shutdown().await;
}

#[tokio::test]
async fn the_runtime_managed_cache_write_does_not_reload_twice_or_on_the_next_send() {
    let (core, peer, file) = rig("turn-source-cache").await;
    send(&core, "chat").await.unwrap();
    *peer.cache_file.lock_or_recover() = Some(
        core.shared
            .instructions
            .own_home
            .join("managed_config_cache.json"),
    );
    std::fs::write(file, "# one person edit\n").unwrap();
    send(&core, "chat").await.unwrap();
    send(&core, "chat").await.unwrap();
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "config/reload")
            .count(),
        1
    );
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        3
    );
    core.shutdown().await;
}
#[tokio::test]
async fn a_second_person_edit_is_reloaded_and_continuous_edits_refuse_at_the_bound() {
    let (core, peer, file) = rig("turn-source-continuous").await;
    send(&core, "chat").await.unwrap();
    std::fs::write(&file, "# first edit\n").unwrap();
    *peer.edit_file.lock_or_recover() = Some(file);
    let error = send(&core, "chat").await.unwrap_err();
    assert_eq!(error.server_code.as_deref(), Some("ruleSourcesChanged"));
    assert_eq!(error.message, vw_vocabulary::texts::RULE_SOURCES_CHANGED);
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "config/reload")
            .count(),
        2
    );
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "turn/start")
            .count(),
        1
    );
    *peer.edit_file.lock_or_recover() = None;
    send(&core, "chat").await.unwrap();
    assert_eq!(
        peer.methods("chat")
            .iter()
            .filter(|m| *m == "config/reload")
            .count(),
        3
    );
    core.shutdown().await;
}

#[tokio::test]
async fn unchanged_send_preserves_a_session_grant_without_an_event_and_changed_source_revokes_it() {
    let (core, _peer, file) = rig("turn-source-grants").await;
    std::fs::write(&file, "[tools.vw_process_start]\npermission='ask'\n").unwrap();
    send(&core, "chat").await.unwrap();
    let entry = json!({"detail":{"kind":"approval","effect":{"kind":"tool","toolName":"mcp_vw.process_start","input":{"command":"echo hi","cwd":"/work"}},"requiredPermissions":[]}});
    let scope = crate::ask::grants::scope_of(&entry);
    core.shared
        .ask_grants
        .note_callback("choice", "chat", "chat", scope);
    let mut pending = core.shared.ask_grants.claim("choice").unwrap();
    super::capture_claimed_rule(&core.shared, &mut pending).await;
    core.shared
        .ask_grants
        .keep(pending, vw_ask::AnsweredBy::Person, 1)
        .unwrap();
    let kept = core.shared.ask_grants.list();
    assert_eq!(kept.len(), 1);
    let mut events = core.shared.events.subscribe();
    send(&core, "chat").await.unwrap();
    assert_eq!(core.shared.ask_grants.list(), kept);
    assert_eq!(
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|e| matches!(e, crate::CoreEvent::AskGrants { .. }))
            .count(),
        0
    );
    std::fs::write(
        file,
        "[tools.vw_process_start]\npermission='ask'\n# a source change\n",
    )
    .unwrap();
    send(&core, "chat").await.unwrap();
    assert_eq!(
        core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    assert_eq!(
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|e| matches!(e, crate::CoreEvent::AskGrants { .. }))
            .count(),
        1
    );
    core.shutdown().await;
}
#[tokio::test]
async fn unchanged_send_source_sample_cost_twenty_observations() {
    let (core, _peer, _file) = rig("turn-source-sample-cost").await;
    send(&core, "chat").await.unwrap();
    let mut milliseconds = Vec::new();
    for _ in 0..20 {
        let before = std::time::Instant::now();
        let _ = super::turn_sources::sample(&core, "chat").await.unwrap();
        milliseconds.push(before.elapsed().as_secs_f64() * 1000.0);
    }
    milliseconds.sort_by(f64::total_cmp);
    eprintln!(
        "TURN_SOURCE_SAMPLE count=20 median_ms={:.3} worst_ms={:.3}",
        f64::midpoint(milliseconds[9], milliseconds[10]),
        milliseconds[19]
    );
    core.shutdown().await;
}

#[tokio::test]
async fn first_work_on_a_saved_chat_reloads_unobserved_rule_sources() {
    use std::sync::atomic::Ordering::SeqCst;
    let (core, peer, file) = rig_with_saved_chats("turn-source-first-reopen").await;
    std::fs::write(file, "[tools.bash]\npermission = \"sometimes\"\n").unwrap();
    peer.reject.store(true, SeqCst);
    let result = send(&core, "chat").await;
    let methods = peer.methods("chat");
    assert!(
        !methods.iter().any(|method| method == "turn/start"),
        "{methods:?}"
    );
    assert!(
        methods.iter().any(|method| method == "config/reload"),
        "{methods:?}"
    );
    assert!(result.is_err());
    assert_eq!(peer.methods("other"), Vec::<String>::new());
    core.shutdown().await;
}

#[tokio::test]
async fn changed_rule_sources_are_checked_before_queue_retry_and_run_now() {
    use std::sync::atomic::Ordering::SeqCst;
    for (method, params) in [
        (
            "session/turn/enqueue",
            json!({
                "sessionId":"chat","entries":[{"role":"user","content":[{"type":"text","text":"queued"}]}]
            }),
        ),
        (
            "session/turn/queue/replace",
            json!({
                "sessionId":"chat","queueItemId":"q1","entries":[{"role":"user","content":[{"type":"text","text":"edited"}]}]
            }),
        ),
        ("session/turn/queue/resume", json!({"sessionId":"chat"})),
        (
            "turn/retry",
            json!({"sessionId":"chat","expectedTurnId":"t0"}),
        ),
        ("loops/run", json!({"sessionId":"chat","loopId":"loop1"})),
    ] {
        let (core, peer, file) = rig(&format!("turn-source-{}", method.replace('/', "-"))).await;
        send(&core, "chat").await.unwrap();
        std::fs::write(file, "[tools.bash]\npermission = \"sometimes\"\n").unwrap();
        peer.reject.store(true, SeqCst);
        let result = core.forward(Origin::Ui, method, params, None).await;
        let methods = peer.methods("chat");
        core.shutdown().await;
        assert!(
            methods.iter().any(|call| call == "config/reload"),
            "{method}: {methods:?}"
        );
        assert!(
            !methods.iter().any(|call| call == method),
            "{method}: {methods:?}"
        );
        assert!(result.is_err());
    }
}
