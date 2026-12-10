//! Regression tests for `channels.rs`; uses the parent module and is called by Cargo tests.
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use vw_rpc::{ConnectionBuilder, ConnectionConfig, DeathCause, MultiplexerBuilder, RpcError};
use vw_supervisor::{NoSecret, Supervisor, SupervisorConfig};

use super::Channels;

#[tokio::test]
async fn a_failed_credential_mint_refuses_a_new_session_before_forwarding() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    let tools = fixture.core.shared.agent_tools.as_ref().unwrap();
    tools
        .fail_next_mint
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let error = fixture
        .core
        .shared
        .channels
        .request("session/start", json!({"agentConfig": {}}))
        .await
        .unwrap_err();
    assert!(matches!(error, RpcError::Local { .. }), "{error:?}");
    let mapped = crate::CoreError::from_rpc("session/start", &error);
    assert_eq!(mapped.code, crate::ErrorCode::ServerUnavailable);
    fixture.finish().await;
}

#[tokio::test]
async fn a_session_open_without_an_injected_registration_is_refused_locally() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    // Missing sessionId makes injection return None. A failed credential mint uses that same result.
    let error = fixture
        .core
        .shared
        .channels
        .request("session/resume", json!({}))
        .await
        .unwrap_err();
    assert!(matches!(error, RpcError::Local { .. }), "{error:?}");
    let mapped = crate::CoreError::from_rpc("session/resume", &error);
    assert_eq!(mapped.code, crate::ErrorCode::ServerUnavailable);
    fixture.finish().await;
}

#[tokio::test]
async fn background_stop_with_no_original_channel_never_falls_back_to_lobby() {
    let core = crate::offline_core::start("stop-no-lobby-fallback").await;
    assert!(!core.shared.channels.has_channel("original"));
    let reply = core
        .shared
        .channels
        .request_routed(
            "session/backgroundProcess/stop",
            json!({"sessionId":"original", "processId":"p"}),
        )
        .await;
    assert!(matches!(reply, Err(RpcError::Timeout { after, .. }) if after == Duration::ZERO));
    assert!(!core.shared.channels.has_channel("original"));
    core.shutdown().await;
}

/// Closing a channel is not itself proof that the native chat lease was released. If no Vibe
/// lease service can confirm the handoff, Stop must return an error instead of `stopped: true`.
#[tokio::test]
async fn stop_does_not_claim_success_without_a_native_lease_receipt() {
    let core = crate::offline_core::start("stop-release-receipt").await;
    let _ = core.shared.store.load(
        serde_json::json!({"session":{"id":"s","harness":"unified","cwd":"/w","status":{"type":"idle"}},"turns":[],"history":[]}),
        vw_session::LoadKind::New,
    );
    let (stdout, peer) = tokio::io::duplex(1024);
    let (stdin, _input) = tokio::io::duplex(1024);
    let conn = ConnectionBuilder::new(ConnectionConfig::default()).start(stdout, stdin);
    core.shared.channels.bind("s", conn, (1, 7));
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(peer);
    });
    let result = crate::stop_tree::stop(&core, "s").await;
    let error =
        result.expect_err("a channel ACK without a native lease receipt cannot finish Stop");
    assert_eq!(error.code, crate::ErrorCode::ServerUnavailable);
    assert_eq!(
        error.message,
        "Vibe Work could not confirm that this chat's work has ended. Check the chat when it reconnects."
    );
}

#[tokio::test]
async fn a_late_turn_conflict_keeps_the_owned_channel_after_delete_is_refused() {
    let core = crate::offline_core::start("late-delete-conflict").await;
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"chat","status":{"type":"idle"}},
                "turns":[{"id":"finished","status":"completed"}],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    assert!(core.shared.history_loading.completed_idle("chat"));
    let (client, server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let conn = ConnectionBuilder::new(ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat", conn, (0, 77));
    let (release, held) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "session/delete");
        let reply = json!({"jsonrpc":"2.0","id":request["id"],
            "error":{"code":"conflict","message":"A late turn started"}});
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        let _ = held.await;
    });
    let refused = core
        .shared
        .channels
        .request_routed("session/delete", json!({"sessionId":"chat"}))
        .await;
    assert!(matches!(refused, Err(vw_rpc::RpcError::Remote { .. })));
    assert_eq!(core.shared.channels.key_of("chat"), Some((0, 77)));
    release.send(()).unwrap();
    peer.await.unwrap();
    core.shutdown().await;
}

#[tokio::test]
async fn uncertain_copy_delete_keeps_the_channel_when_session_state_is_missing() {
    let mut outcomes = Vec::new();
    for missing in ["owner", "peer"] {
        let core = crate::offline_core::start_with(missing, |config, dir| {
            config.changes_dir = Some(dir.join("changes"));
        })
        .await;
        let shared = &core.shared;
        let folder = shared.worktrees.vibe_root().join("copy");
        std::fs::create_dir_all(&folder).unwrap();
        shared
            .worktrees
            .records()
            .unwrap()
            .put(&vw_worktrees::Record {
                session_id: "owner".into(),
                repo_root: folder.clone(),
                base_name: "main".into(),
                base_commit: "unused".into(),
                branch: "copy".into(),
                folder: "copy".into(),
                created_branch: true,
                created_at_ms: 1,
                decision: None,
                session_deleted: false,
            })
            .unwrap();
        for id in ["owner", "peer"] {
            if id != missing {
                let _ = shared
                    .store
                    .load(
                        json!({"session":{"id":id,"cwd":folder,"status":{"type":"idle"},
                            "worktree":{"path":folder}},"turns":[],"history":[]}),
                        vw_session::LoadKind::New,
                    )
                    .unwrap();
            }
        }
        let (client, mut server) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(client);
        let conn = ConnectionBuilder::new(ConnectionConfig::default()).start(read, write);
        shared.channels.bind_test_peer("owner", conn, (0, 77));
        let peer = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let _ = server.read_to_end(&mut Vec::new()).await;
        });
        let (client, _server) = tokio::io::duplex(4096);
        let (read, write) = tokio::io::split(client);
        let conn = ConnectionBuilder::new(ConnectionConfig::default()).start(read, write);
        shared.channels.bind_test_peer("peer", conn, (0, 78));
        let result = shared
            .channels
            .request_routed("session/delete", json!({"sessionId":"owner"}))
            .await;
        let error = crate::CoreError::from_rpc("session/delete", &result.unwrap_err());
        outcomes.push((error.code, shared.channels.key_of("owner")));
        peer.abort();
        core.shutdown().await;
    }
    assert_eq!(
        outcomes,
        [(crate::ErrorCode::Denied, Some((0, 77))); 2],
        "missing owner state and missing live-peer state both leave the owner connected",
    );
}

#[tokio::test]
async fn delete_close_keeps_work_admission_until_the_channel_has_settled() {
    use tokio::io::AsyncReadExt;

    let core = crate::offline_core::start("cancel-delete-close").await;
    let shared = &core.shared;
    let folder = shared.worktrees.vibe_root().parent().unwrap();
    std::fs::create_dir_all(folder).unwrap();
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"owner","cwd":folder,"status":{"type":"idle"}},
                "turns":[],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let (client, mut server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let conn = ConnectionBuilder::new(ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("owner", conn, (0, 77));
    let channels = Arc::clone(&shared.channels);
    let deleting = tokio::spawn(async move {
        channels
            .request_routed("session/delete", json!({"sessionId":"owner"}))
            .await
    });
    let admission = &shared.worktrees.copy_close_admission;
    tokio::time::timeout(Duration::from_secs(2), server.read_to_end(&mut Vec::new()))
        .await
        .unwrap()
        .unwrap();
    assert!(
        admission.try_read().is_err(),
        "close is waiting for its peer"
    );
    deleting.abort();
    assert!(deleting.await.unwrap_err().is_cancelled());
    assert!(
        admission.try_read().is_err(),
        "cancellation cannot admit work during close"
    );
    drop(server);
    let guard = tokio::time::timeout(Duration::from_secs(2), admission.read())
        .await
        .unwrap();
    drop(guard);
    core.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn turn_can_attach_with_a_delete_writer_queued() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let rig = super::test_server::Rig::new("queued-copy-delete").await;
    rig.completed_turn();
    rig.core
        .forward(
            crate::Origin::Ui,
            "session/start",
            json!({"agentConfig":{"cwd":rig.root}}),
            None,
        )
        .await
        .unwrap();
    let shared = &rig.core.shared;
    assert!(shared.channels.has_channel("started"));
    assert!(!shared.channels.has_channel("peer"));

    // Pause the implicit attach before native resume while an earlier reader keeps
    // Delete queued. Moving the turn's own reader above attach would keep that
    // writer queued even after the earlier reader leaves.
    let admission = &shared.worktrees.copy_close_admission;
    let earlier = admission.read().await;
    rig.hold_next_lease_read();
    let core = rig.core.clone();
    let turn = tokio::spawn(async move {
        core.forward(
            crate::Origin::Ui,
            "turn/start",
            json!({"sessionId":"peer","message":[{"type":"text","text":"Hello"}]}),
            None,
        )
        .await
    });
    rig.reached("lease-held").await;
    let mut delete = Box::pin(crate::worktrees_deleted::close_uncertain(shared, "started"));
    assert!(poll_fn(|cx| Poll::Ready(delete.as_mut().poll(cx).is_pending())).await);
    assert!(
        admission.try_read().is_err(),
        "Delete is queued as a writer"
    );
    assert_eq!(rig.sent("session/resume"), 0);

    rig.release_lease();
    drop(earlier);
    let (closed, sent) =
        tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(delete, turn) })
            .await
            .expect("queued Delete and the turn's implicit attach must both finish");
    closed.unwrap();
    sent.unwrap().unwrap();
    assert!(!shared.channels.has_channel("started"));
    assert!(shared.channels.has_channel("peer"));
    assert_eq!(rig.sent("session/resume"), 1);
    assert_eq!(rig.sent("turn/start"), 1);
    rig.finish().await;
}

#[tokio::test]
async fn late_failure_cannot_close_replacement_channel() {
    let path = std::env::current_exe().unwrap();
    let config = SupervisorConfig::new(path.clone(), path.clone(), path.clone());
    let supervisor = Arc::new(Supervisor::start_pending(
        config,
        Arc::new(NoSecret),
        "unit test".to_owned(),
    ));
    let (feeds, _received) = mpsc::unbounded_channel();
    let leases = Arc::new(crate::session_lease::Leases::new(&path, None).unwrap());
    let approvals = Arc::new(crate::plugin_approvals::PluginApprovals::new(&path).unwrap());
    let channels = Channels::new(
        supervisor,
        Duration::from_millis(10),
        feeds,
        None,
        leases,
        approvals,
        Arc::new(crate::history_loading::HistoryLoading::new(
            vw_session::SessionStore::new(),
        )),
    );
    let (stdout, _stdout_peer) = tokio::io::duplex(1024);
    let (stdin, _stdin_peer) = tokio::io::duplex(1024);
    let conn = ConnectionBuilder::new(ConnectionConfig::default()).start(stdout, stdin);
    channels.bind("session", conn, (2, 9));

    assert!(!channels.close_if("session", (1, 8)).await);
    assert_eq!(channels.key_of("session"), Some((2, 9)));
}

/// A conversation Vibe imported under a new id: the attached requests the window sends with the id it knows go
/// to the new id, an offered skill update included.
#[tokio::test]
async fn an_offered_skill_update_follows_an_imported_conversation() {
    let path = std::env::current_exe().unwrap();
    let config = SupervisorConfig::new(path.clone(), path.clone(), path.clone());
    let supervisor = Arc::new(Supervisor::start_pending(
        config,
        Arc::new(NoSecret),
        "unit test".to_owned(),
    ));
    let (feeds, _received) = mpsc::unbounded_channel();
    let leases = Arc::new(crate::session_lease::Leases::new(&path, None).unwrap());
    let approvals = Arc::new(crate::plugin_approvals::PluginApprovals::new(&path).unwrap());
    let channels = Channels::new(
        supervisor,
        Duration::from_millis(10),
        feeds,
        None,
        leases,
        approvals,
        Arc::new(crate::history_loading::HistoryLoading::new(
            vw_session::SessionStore::new(),
        )),
    );
    super::locked(&channels.inner)
        .imported
        .insert("cli-id".into(), "imported-id".into());
    for method in ["skills/setVersion", "skills/setLatest", "skills/installed"] {
        let mut params = serde_json::json!({"sessionId": "cli-id", "name": "release-notes"});
        channels.canonical_params(method, &mut params);
        assert_eq!(params["sessionId"], "imported-id", "{method}");
    }
    // A composer's runtime read for the chosen row follows the conversation to its new id too: under the old
    // id it would go to the lobby, which refuses it. Stored-history reads keep their own id.
    let mut params = serde_json::json!({"sessionId": "cli-id"});
    channels.canonical_params("runtime/read", &mut params);
    assert_eq!(params["sessionId"], "imported-id", "runtime/read");
    let mut params = serde_json::json!({"sessionId": "cli-id"});
    channels.canonical_params("session/read", &mut params);
    assert_eq!(params["sessionId"], "cli-id", "session/read");
}

#[tokio::test]
async fn client_closed_channel_releases_only_its_still_bound_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = std::env::current_exe().unwrap();
    let config = SupervisorConfig::new(path.clone(), path.clone(), path.clone());
    let supervisor = Arc::new(Supervisor::start_pending(
        config,
        Arc::new(NoSecret),
        "unit test".to_owned(),
    ));
    let (feeds, _received) = mpsc::unbounded_channel();
    let leases = Arc::new(
        crate::session_lease::Leases::new(dir.path(), Some(&dir.path().join("first"))).unwrap(),
    );
    let claimant =
        crate::session_lease::Leases::new(dir.path(), Some(&dir.path().join("claimant"))).unwrap();
    let approvals = Arc::new(crate::plugin_approvals::PluginApprovals::new(dir.path()).unwrap());
    let channels = Channels::new(
        supervisor,
        Duration::from_millis(10),
        feeds,
        None,
        Arc::clone(&leases),
        approvals,
        Arc::new(crate::history_loading::HistoryLoading::new(
            vw_session::SessionStore::new(),
        )),
    );
    let (stdout, stdout_peer) = tokio::io::duplex(1024);
    let (stdin, _stdin_peer) = tokio::io::duplex(1024);
    let stopped = ConnectionBuilder::new(ConnectionConfig::default()).start(stdout, stdin);
    let (other_stdout, _other_stdout_peer) = tokio::io::duplex(1024);
    let (other_stdin, _other_stdin_peer) = tokio::io::duplex(1024);
    let other =
        ConnectionBuilder::new(ConnectionConfig::default()).start(other_stdout, other_stdin);
    channels.bind("stopped", stopped.clone(), (1, 7));
    channels.bind("other", other, (1, 8));
    leases.retain("stopped", (1, 7), leases.claim("stopped").unwrap());
    leases.retain("other", (1, 8), leases.claim("other").unwrap());
    assert!(claimant.claim("stopped").is_err());
    stopped.close_input().await;
    drop(stdout_peer);
    assert_eq!(stopped.closed().await.cause, DeathCause::ClosedByClient);
    assert_eq!(channels.lost((1, 7)).as_deref(), Some("stopped"));
    assert!(claimant.claim("stopped").is_ok());
    assert_eq!(channels.lost((1, 7)), None, "the binding ends once");
    assert_eq!(channels.lost((9, 9)), None, "no binding is a no-op");
    assert_eq!(channels.key_of("other"), Some((1, 8)));
    assert!(
        claimant.claim("other").is_err(),
        "the other chat keeps its lease"
    );
}

#[tokio::test]
async fn shared_process_close_fails_a_pending_chat_without_losing_its_restart_binding() {
    let dir = tempfile::tempdir().unwrap();
    let path = std::env::current_exe().unwrap();
    let supervisor = Arc::new(Supervisor::start_pending(
        SupervisorConfig::new(path.clone(), path.clone(), path),
        Arc::new(NoSecret),
        "unit test".to_owned(),
    ));
    let (feeds, _received) = mpsc::unbounded_channel();
    let leases = Arc::new(
        crate::session_lease::Leases::new(dir.path(), Some(&dir.path().join("first"))).unwrap(),
    );
    let claimant =
        crate::session_lease::Leases::new(dir.path(), Some(&dir.path().join("claimant"))).unwrap();
    let channels = Channels::new(
        supervisor,
        Duration::from_millis(10),
        feeds,
        None,
        Arc::clone(&leases),
        Arc::new(crate::plugin_approvals::PluginApprovals::new(dir.path()).unwrap()),
        Arc::new(crate::history_loading::HistoryLoading::new(
            vw_session::SessionStore::new(),
        )),
    );
    let (output, _peer_output) = tokio::io::duplex(4096);
    let (input, peer_input) = tokio::io::duplex(4096);
    let mux = MultiplexerBuilder::new(ConnectionConfig {
        interrupt_before_close: true,
        close_timeout: Duration::from_millis(100),
        ..ConnectionConfig::default()
    })
    .start(output, input);
    let first = mux.open_channel().unwrap();
    let second = mux.open_channel().unwrap();
    channels.bind("first", first.clone(), (1, 1));
    channels.bind("second", second.clone(), (1, 2));
    leases.retain("second", (1, 2), leases.claim("second").unwrap());
    assert!(claimant.claim("second").is_err());

    let (peer_input, _) = tokio::io::split(peer_input);
    let mut lines = BufReader::new(peer_input).lines();
    let pending = tokio::spawn({
        let second = second.clone();
        async move {
            second
                .request("loops/list", json!({"sessionId":"second"}))
                .await
        }
    });
    let sent = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&sent).unwrap()["channelId"],
        "2"
    );

    // The first chat cannot verify close; the mux fails every pending call before stdout EOF.
    first.close_input().await;
    let report = tokio::time::timeout(Duration::from_secs(1), second.closed())
        .await
        .unwrap();
    assert!(matches!(report.cause, DeathCause::Wedged { .. }));
    let failed = tokio::time::timeout(Duration::from_secs(1), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(matches!(failed, RpcError::ServerDead(_)));
    assert!(second.process_died());
    assert_eq!(channels.lost((1, 2)), None);
    assert_eq!(channels.session_of((1, 2)).as_deref(), Some("second"));
    assert!(claimant.claim("second").is_err());
}
