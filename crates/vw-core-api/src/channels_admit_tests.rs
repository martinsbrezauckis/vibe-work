//! A command server added to a project's Vibe config during a wait that follows every earlier check is
//! refused before the registry hands the request to the connection. The tested channel and restore state are released.
//! Waits are held with barriers: a server that answers the new channel's `initialize` only when told to, the
//! per-chat lock and the plugin sweep's lock. Uses a stdio mux peer, the supervisor, the registry and the gate.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::admit::READING_METHODS;
use super::test_server::Rig;
use crate::routing::{Route, route};
use crate::{ErrorCode, Origin};

/// Added by another chat's agent, or by any program, while a request waits.
const STDIO_ENTRY: &str = "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n";
/// A remote server needs no check: it starts no command.
const HTTP_ENTRY: &str =
    "[[mcp_servers]]\nname='remote'\ntransport='http'\nurl='https://example.invalid/mcp'\n";

fn assert_blocked(error: &crate::CoreError) {
    assert_eq!(error.code, ErrorCode::Denied, "{error:?}");
    assert_eq!(
        error.server_code.as_deref(),
        Some("projectCommandServerBlocked"),
        "{error:?}"
    );
}

/// How many refusals and alerts a request left behind, so a late refusal can be compared with an early one.
fn drained(events: &mut tokio::sync::broadcast::Receiver<crate::event::CoreEvent>) -> usize {
    let mut count = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            crate::event::CoreEvent::Refused { .. } | crate::event::CoreEvent::Alert { .. }
        ) {
            count += 1;
        }
    }
    count
}

#[tokio::test]
async fn plugin_info_and_explicit_refresh_attach_the_named_detached_chat() {
    let rig = Rig::new("detached-plugin-requests").await;
    rig.require_plugin_channel();
    rig.completed_turn();
    let core = &rig.core;
    for id in ["info-first", "refresh-first"] {
        core.view_session(Origin::Ui, Some(id.to_owned()))
            .await
            .unwrap();
        assert!(!core.shared.channels.has_channel(id));
    }

    let params = json!({"sessionId":"info-first"});
    let info = core
        .forward(Origin::Ui, "plugin/info", params.clone(), None)
        .await;
    let refreshed = core.refresh_plugins("refresh-first").await;
    assert!(
        info.is_ok(),
        "plugin info failed on the detached chat: {info:?}"
    );
    assert!(
        matches!(refreshed, Ok(false)),
        "refresh failed: {refreshed:?}"
    );
    for id in ["info-first", "refresh-first"] {
        assert!(core.shared.channels.has_channel(id));
    }
    let calls = rig.log("calls");
    for (id, method) in [
        ("info-first", "plugin/info"),
        ("refresh-first", "plugin/reload"),
    ] {
        let relevant: Vec<_> = calls.iter().filter(|row| row["sessionId"] == id).collect();
        let resume = relevant
            .iter()
            .position(|row| row["method"] == "session/resume")
            .unwrap();
        let plugin = relevant
            .iter()
            .position(|row| row["method"] == method)
            .unwrap();
        assert!(resume < plugin);
        assert_eq!(relevant[resume]["channel"], relevant[plugin]["channel"]);
    }
    assert_eq!(rig.sent("turn/start"), 0);
    rig.finish().await;
}

#[tokio::test]
async fn a_start_or_continue_refused_after_the_channel_opened_sends_nothing_and_closes_it() {
    for method in ["session/start", "session/continue"] {
        let rig = Rig::new(&format!("new-{}", method.replace('/', "-"))).await;
        let params = json!({"agentConfig":{"cwd": rig.root}});
        rig.hold_next_open();
        let core = rig.core.clone();
        let sent = params.clone();
        let call =
            tokio::spawn(async move { core.forward(Origin::DebugApi, method, sent, None).await });
        let channel = rig.reached("open-held").await;
        assert!(!call.is_finished(), "{method} did not wait for the channel");
        // The first check passed on a clean folder; the new channel is still in its handshake.
        rig.write_config(STDIO_ENTRY);
        rig.release();
        let error = call
            .await
            .unwrap()
            .expect_err("the request reached Vibe after the folder gained a command server");
        assert_blocked(&error);
        assert_eq!(rig.sent(method), 0, "{method} was sent");
        rig.closed(&channel).await;
        assert_eq!(rig.core.shared.channels.open_channels().len(), 0);
        // Nothing stays taken: once the entry is gone, the same request works.
        rig.remove_config();
        rig.core
            .forward(Origin::DebugApi, method, params, None)
            .await
            .unwrap();
        assert_eq!(rig.sent(method), 1);
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_client_resume_refused_after_the_channel_opened_sends_nothing_and_leaves_no_restore() {
    let rig = Rig::new("client-resume").await;
    let params = json!({"sessionId":"chat"});
    rig.hold_next_open();
    let core = rig.core.clone();
    let sent = params.clone();
    let call = tokio::spawn(async move {
        core.forward(Origin::DebugApi, "session/resume", sent, None)
            .await
    });
    let channel = rig.reached("open-held").await;
    assert!(!call.is_finished());
    rig.write_config(STDIO_ENTRY);
    rig.release();
    let error = call
        .await
        .unwrap()
        .expect_err("the resume reached Vibe after the folder gained a command server");
    assert_blocked(&error);
    assert_eq!(rig.sent("session/resume"), 0);
    rig.closed(&channel).await;
    let channels = &rig.core.shared.channels;
    assert!(!channels.has_channel("chat"));
    assert!(!channels.is_restoring("chat"));
    assert_eq!(channels.open_channels().len(), 0);
    rig.remove_config();
    rig.core
        .forward(Origin::DebugApi, "session/resume", params, None)
        .await
        .unwrap();
    assert_eq!(rig.sent("session/resume"), 1);
    assert!(rig.core.shared.channels.has_channel("chat"));
    rig.finish().await;
}

#[tokio::test]
async fn a_reopen_for_a_send_refused_after_the_channel_opened_resumes_nothing_and_sends_nothing() {
    let rig = Rig::new("reopen").await;
    let mut events = rig.core.shared.events.subscribe();
    let message = json!({
        "sessionId":"chat", "message":[{"type":"text","text":"Continue"}]
    });
    // The reference: the entry is already there when the request arrives, so the first check refuses it.
    rig.write_config(STDIO_ENTRY);
    let early = rig
        .core
        .forward(Origin::Ui, "turn/start", message.clone(), None)
        .await
        .expect_err("a project with a command server must refuse the send");
    assert_blocked(&early);
    let early_events = drained(&mut events);
    rig.remove_config();

    // The reopen first reads the chat's lease holder on a channel of its own. Hold that read, so the next channel
    // the server is asked to open is the one the resume itself writes to.
    rig.hold_next_lease_read();
    let core = rig.core.clone();
    let sent = message.clone();
    let call =
        tokio::spawn(async move { core.forward(Origin::Ui, "turn/start", sent, None).await });
    rig.reached("lease-held").await;
    rig.hold_next_open();
    rig.release_lease();
    let channel = rig.reached("open-held").await;
    assert!(rig.core.shared.channels.is_restoring("chat"));
    rig.write_config(STDIO_ENTRY);
    rig.release();
    let late = call
        .await
        .unwrap()
        .expect_err("the reopen reached Vibe after the folder gained a command server");
    assert_blocked(&late);
    assert_eq!(rig.sent("session/resume"), 0);
    assert_eq!(rig.sent("turn/start"), 0);
    rig.closed(&channel).await;
    let channels = &rig.core.shared.channels;
    assert!(!channels.has_channel("chat"));
    assert!(!channels.is_restoring("chat"), "the restore mark was kept");
    assert_eq!(channels.open_channels().len(), 0);
    assert_eq!(
        drained(&mut events),
        early_events,
        "the late refusal told the person more than the early one"
    );
    // The chat is not marked stuck and the next attempt, with the entry gone, goes through.
    assert!(!rig.core.shared.stuck.is_stuck("chat"));
    rig.remove_config();
    rig.core
        .forward(Origin::Ui, "turn/start", message, None)
        .await
        .unwrap();
    assert_eq!(rig.sent("session/resume"), 1);
    assert_eq!(rig.sent("turn/start"), 1);
    rig.finish().await;
}

#[tokio::test]
async fn an_unchanged_or_remote_only_config_still_opens_every_route() {
    for config in [None, Some(HTTP_ENTRY)] {
        let rig = Rig::new(&format!("controls-{}", config.is_some())).await;
        if let Some(config) = config {
            rig.write_config(config);
        }
        rig.core
            .forward(
                Origin::DebugApi,
                "session/start",
                json!({"agentConfig":{"cwd": rig.root}}),
                None,
            )
            .await
            .unwrap();
        rig.core
            .forward(
                Origin::Ui,
                "turn/start",
                json!({"sessionId":"chat","message":[{"type":"text","text":"Continue"}]}),
                None,
            )
            .await
            .unwrap();
        // The channel exists now: a second resume uses it.
        let key = rig.core.shared.channels.key_of("chat");
        rig.core
            .forward(
                Origin::DebugApi,
                "session/resume",
                json!({"sessionId":"chat"}),
                None,
            )
            .await
            .unwrap();
        assert_eq!(rig.core.shared.channels.key_of("chat"), key);
        assert_eq!(rig.sent("session/start"), 1);
        assert_eq!(rig.sent("session/resume"), 2);
        rig.finish().await;
    }
}

// The registry alone, with a peer that records what reaches it: a chat's own channel exists, so the waits
// are the per-chat lock and the plugin sweep.

struct Peer {
    core: crate::Core,
    methods: Arc<Mutex<Vec<(String, String)>>>,
}

impl Peer {
    async fn new(name: &str) -> Self {
        let core = crate::offline_core::start(name).await;
        let methods = Arc::default();
        drop(crate::refresh_notice_tests::attach_mock_channel(
            &core,
            "chat",
            900,
            Arc::clone(&methods),
        ));
        Self { core, methods }
    }

    /// The folder every request is checked against: the core's own working folder.
    fn write_config(&self, text: &str) {
        let project = self.core.shared.default_cwd.join(".vibe");
        std::fs::create_dir_all(&project)
            .unwrap_or_else(|error| panic!("creating project folder failed: {error}"));
        std::fs::write(project.join("config.toml"), text)
            .unwrap_or_else(|error| panic!("writing project config failed: {error}"));
    }

    fn reached(&self, method: &str) -> usize {
        self.methods
            .lock()
            .unwrap_or_else(|error| panic!("locking recorded methods failed: {error}"))
            .iter()
            .filter(|(_, sent)| sent == method)
            .count()
    }
}

#[tokio::test]
async fn a_resume_on_a_chats_own_channel_is_refused_after_the_wait_for_its_lock() {
    let peer = Peer::new("resume-admit-live").await;
    let channels = &peer.core.shared.channels;
    let key = channels.key_of("chat");
    let lock = channels.session_lock("chat");
    let held = lock.lock().await;
    let core = peer.core.shared.clone();
    let call = tokio::spawn(async move {
        core.channels
            .request("session/resume", json!({"sessionId":"chat"}))
            .await
    });
    assert!(!call.is_finished());
    peer.write_config(STDIO_ENTRY);
    drop(held);
    let error = call
        .await
        .unwrap()
        .expect_err("the resume reached the chat's channel");
    let error = crate::CoreError::from_rpc("session/resume", &error);
    assert_blocked(&error);
    assert_eq!(peer.reached("session/resume"), 0);
    // The chat's own channel and its restore state are as they were.
    assert_eq!(channels.key_of("chat"), key);
    assert!(channels.has_channel("chat"));
    assert!(!channels.is_restoring("chat"));
    peer.core.shutdown().await;
}

#[tokio::test]
async fn a_resume_on_a_chats_own_channel_goes_through_when_the_config_is_unchanged() {
    let peer = Peer::new("resume-admit-live-clean").await;
    let channels = &peer.core.shared.channels;
    let lock = channels.session_lock("chat");
    let held = lock.lock().await;
    let core = peer.core.shared.clone();
    let call = tokio::spawn(async move {
        core.channels
            .request("session/resume", json!({"sessionId":"chat"}))
            .await
    });
    drop(held);
    call.await.unwrap().unwrap();
    assert_eq!(peer.reached("session/resume"), 1);
    peer.core.shutdown().await;
}

#[tokio::test]
async fn a_request_held_in_the_plugin_sweep_is_checked_after_it() {
    for method in ["session/fork", "plugin/reload"] {
        let peer = Peer::new(&format!("resume-admit-sweep-{}", method.replace('/', "-"))).await;
        let channels = &peer.core.shared.channels;
        let sweep = channels.plugin_approvals.mutations.lock().await;
        let core = peer.core.shared.clone();
        let params = json!({"sessionId":"chat","sourceSessionId":"chat"});
        let call = tokio::spawn(async move { core.channels.request(method, params).await });
        assert!(!call.is_finished());
        peer.write_config(STDIO_ENTRY);
        drop(sweep);
        let error = call
            .await
            .unwrap()
            .expect_err("the request reached the chat's channel");
        assert_blocked(&crate::CoreError::from_rpc(method, &error));
        assert_eq!(peer.reached(method), 0, "{method} was sent");
        assert!(channels.has_channel("chat"));
        peer.core.shutdown().await;
    }
}

#[tokio::test]
async fn every_request_that_makes_vibe_read_the_project_is_refused_before_connection_handoff() {
    let peer = Peer::new("resume-admit-session-route").await;
    peer.write_config(STDIO_ENTRY);
    let mut events = peer.core.shared.events.subscribe();
    for method in [
        "session/fork",
        "config/reload",
        "mcp_catalog/refresh",
        "mcp/refresh",
        "plugin/reload",
        "workspace/trust/decision",
    ] {
        let error = peer
            .core
            .shared
            .channels
            .request(method, json!({"sessionId":"chat","sourceSessionId":"chat"}))
            .await
            .expect_err("the request reached the chat's channel");
        assert_blocked(&crate::CoreError::from_rpc(method, &error));
        assert_eq!(peer.reached(method), 0, "{method} was sent");
    }
    assert_eq!(drained(&mut events), 0, "the last check told the person");
    peer.core.shutdown().await;
}

#[tokio::test]
async fn requests_that_do_not_make_vibe_read_the_project_are_not_checked_again() {
    let peer = Peer::new("resume-admit-unchecked").await;
    peer.write_config(STDIO_ENTRY);
    for method in [
        "turn/start",
        "turn/steer",
        "session/history/clear",
        "session/rewind",
        "mcp_catalog/toggle",
        "config/write",
        "runtime/read",
    ] {
        peer.core
            .shared
            .channels
            .request(method, json!({"sessionId":"chat"}))
            .await
            .unwrap();
        assert_eq!(peer.reached(method), 1, "{method} was held back");
    }
    peer.core.shutdown().await;
}

#[tokio::test]
async fn a_registry_without_its_core_refuses_the_requests_it_cannot_check() {
    let path = std::env::current_exe().unwrap();
    let supervisor = Arc::new(vw_supervisor::Supervisor::start_pending(
        vw_supervisor::SupervisorConfig::new(path.clone(), path.clone(), path.clone()),
        Arc::new(vw_supervisor::NoSecret),
        "unit test".to_owned(),
    ));
    let (feeds, _received) = tokio::sync::mpsc::unbounded_channel();
    let channels = super::Channels::new(
        supervisor,
        Duration::from_millis(10),
        feeds,
        None,
        Arc::new(crate::session_lease::Leases::new(&path, None).unwrap()),
        Arc::new(crate::plugin_approvals::PluginApprovals::new(&path).unwrap()),
        Arc::new(crate::history_loading::HistoryLoading::new(
            vw_session::SessionStore::new(),
        )),
    );
    let (output, _peer_output) = tokio::io::duplex(1024);
    let (input, _peer_input) = tokio::io::duplex(1024);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(output, input);
    channels.bind("chat", conn, (1, 1));
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        channels.request_routed("config/reload", json!({"sessionId":"chat"})),
    )
    .await
    .expect("the request was written and waits for an answer")
    .expect_err("a request that cannot be checked must not be written");
    let error = crate::CoreError::from_rpc("config/reload", &error);
    assert_eq!(error.code, ErrorCode::Denied, "{error:?}");
    assert_eq!(
        error.server_code.as_deref(),
        Some("projectCommandServerUncheckable")
    );
}

// The guard: no request that makes Vibe read the project's command servers can be written without the last check.

/// The routes a request can take through the registry, as far as the check is concerned.
#[derive(Clone, Copy, Debug)]
enum Way {
    /// A new channel for a start or a continue.
    New,
    /// `session/resume` for a chat without a channel: a new channel is opened.
    ResumeOnNewChannel,
    /// `session/resume` for a chat that has a live channel.
    ResumeOnOwnChannel,
    /// A request named for a chat whose channel is live.
    SessionWithChannel,
    /// A request named for a chat that has no channel: it falls back to the lobby.
    SessionWithoutChannel,
    /// A request in which the core finds no chat: the id is missing, or it stands in a form the core does not read
    /// (`routing::route` takes a chat only from a string under its exact name). It takes the lobby route, which is
    /// checked like the others: whether Vibe would refuse such a request is not what the check relies on.
    NamesNoChat,
}

use Way::{
    NamesNoChat, New, ResumeOnNewChannel, ResumeOnOwnChannel, SessionWithChannel,
    SessionWithoutChannel,
};

const SESSION_WAYS: &[Way] = &[SessionWithChannel, SessionWithoutChannel, NamesNoChat];

/// The table of Vibe 3.1.5's methods that read the project's command servers from disk, written from the pinned
/// source, with every way the registry can carry each. It is a copy on purpose:
/// the product's list must contain each of these, and each of the product's must have been decided here.
const VIBE_READERS: [(&str, &[Way]); 9] = [
    ("session/start", &[New]),
    ("session/continue", &[New]),
    (
        "session/resume",
        &[ResumeOnNewChannel, ResumeOnOwnChannel, NamesNoChat],
    ),
    ("session/fork", SESSION_WAYS),
    ("config/reload", SESSION_WAYS),
    ("mcp_catalog/refresh", SESSION_WAYS),
    ("mcp/refresh", SESSION_WAYS),
    ("plugin/reload", SESSION_WAYS),
    ("workspace/trust/decision", SESSION_WAYS),
];

fn params_of(way: Way, root: &std::path::Path) -> Value {
    match way {
        New => json!({"agentConfig": {"cwd": root}}),
        ResumeOnNewChannel | ResumeOnOwnChannel | SessionWithChannel => {
            json!({"sessionId": "chat", "sourceSessionId": "chat"})
        }
        SessionWithoutChannel => json!({"sessionId": "ghost", "sourceSessionId": "ghost"}),
        NamesNoChat => json!({}),
    }
}

#[test]
fn the_products_list_is_the_table_of_vibe_methods_that_read_the_project() {
    for (method, _) in VIBE_READERS {
        assert!(
            READING_METHODS.contains(&method),
            "{method} makes Vibe read the project's command servers and is missing from READING_METHODS"
        );
    }
    for method in READING_METHODS {
        assert!(
            VIBE_READERS.iter().any(|(known, _)| *known == method),
            "{method} is in READING_METHODS but was never decided in the table of Vibe's methods"
        );
    }
    // The ways of each method are the routes the registry really gives it.
    let root = std::path::Path::new("/w");
    for (method, ways) in VIBE_READERS {
        for way in ways {
            let routed = route(method, &params_of(*way, root));
            let right = match way {
                New => routed == Route::New,
                ResumeOnNewChannel | ResumeOnOwnChannel => matches!(routed, Route::Resume(_)),
                SessionWithChannel | SessionWithoutChannel => matches!(routed, Route::Session(_)),
                NamesNoChat => routed == Route::Lobby,
            };
            assert!(right, "{method} {way:?} is routed to {routed:?}");
        }
    }
}

/// One request through the registry, with the project's config changed while it waits where the registry has a
/// wait (a held channel handshake, the chat's lock) and before it where it has none. The registry has no check
/// ahead of its write, so the refusal can only come from the last one. Nothing may reach Vibe.
async fn refused_before_handoff(method: &'static str, way: Way) {
    let rig = Rig::new(&format!("matrix-{}-{way:?}", method.replace('/', "-"))).await;
    let channels = rig.core.shared.channels.clone();
    let params = params_of(way, &rig.root);
    let own_channel = matches!(way, ResumeOnOwnChannel | SessionWithChannel);
    if own_channel {
        // A normal reopen of the chat on a clean folder, so that it has a live channel.
        rig.core
            .forward(
                Origin::Ui,
                "turn/start",
                json!({"sessionId": "chat", "message": [{"type": "text", "text": "Continue"}]}),
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("opening the chat failed: {error}"));
        assert!(channels.has_channel("chat"));
    }
    let before = rig.sent(method);
    let request = {
        let (channels, params) = (channels.clone(), params.clone());
        async move { channels.request(method, params).await }
    };
    let (result, opened) = match way {
        New | ResumeOnNewChannel => {
            rig.hold_next_open();
            let call = tokio::spawn(request);
            let channel = rig.reached("open-held").await;
            rig.write_config(STDIO_ENTRY);
            rig.release();
            (
                call.await
                    .unwrap_or_else(|error| panic!("request task failed: {error}")),
                Some(channel),
            )
        }
        ResumeOnOwnChannel => {
            let lock = channels.session_lock("chat");
            let held = lock.lock().await;
            let call = tokio::spawn(request);
            rig.write_config(STDIO_ENTRY);
            drop(held);
            (
                call.await
                    .unwrap_or_else(|error| panic!("request task failed: {error}")),
                None,
            )
        }
        SessionWithChannel | SessionWithoutChannel | NamesNoChat => {
            rig.write_config(STDIO_ENTRY);
            (request.await, None)
        }
    };
    let Err(error) = result else {
        panic!("a request that reads the project was written after the folder changed");
    };
    assert_blocked(&crate::CoreError::from_rpc(method, &error));
    assert_eq!(rig.sent(method), before, "{method} {way:?} was written");
    if let Some(channel) = opened {
        rig.closed(&channel).await;
        assert_eq!(channels.open_channels().len(), 0);
    }
    if own_channel {
        // The chat's own channel is untouched.
        assert!(channels.has_channel("chat"));
    }
    rig.finish().await;
}

#[tokio::test]
async fn every_reading_method_on_every_route_is_refused_before_handoff_when_the_folder_changed() {
    for (method, ways) in VIBE_READERS {
        for way in ways {
            refused_before_handoff(method, *way).await;
        }
    }
}

/// The registry's raw writes: every place in the `channels*.rs` sources that writes a request or a notification to a
/// connection, with the number of such lines, and why it needs no check or has one. A new write, a removed one or
/// a moved one fails here, so it is decided on purpose. The raw writes elsewhere in the crate are requests that
/// the pinned Vibe source answers without reading the project.
#[test]
fn every_raw_write_in_the_registry_is_a_decided_one() {
    let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(sources).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if !name.starts_with("channels")
            || !std::path::Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
            || name.contains("_test")
        {
            continue;
        }
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src")
                .join(&name),
        )
        .unwrap();
        let writes = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| {
                [".request(", ".request_with(", "resume_on(", ".notify("]
                    .iter()
                    .any(|write| line.contains(write))
            })
            .count();
        if writes > 0 {
            found.insert(name, writes);
        }
    }
    let decided = std::collections::BTreeMap::from([
        // A completed idle chat's own delete, a child's interrupt, a guest callback's answer, the lobby write
        // (`lobby_request`, checked by `admit_write` just before), the chat's own channel (checked by `admit_write`
        // just before), a new channel (`admit_opened` before), and the delete that undoes a start: none of them is
        // a method in READING_METHODS, except the three the checks precede.
        ("channels_requests.rs".to_owned(), 7),
        // `resume_on` on the chat's own channel and on a new one; each follows `admit_write` / `admit_opened`.
        ("channels_resume.rs".to_owned(), 2),
    ]);
    assert_eq!(
        found, decided,
        "the registry's raw writes changed: decide whether each new one can carry a method that reads the project"
    );
}

/// No registry wait between its last check and the connection hand-off. This source guard covers the registry
/// only: the connection's in-flight permit and outbound queue can still wait after hand-off.
#[test]
fn registry_does_not_wait_between_last_check_and_connection_handoff() {
    const WRITES: [&str; 4] = [
        ".request(",
        ".request_with(",
        ".request_checked(",
        "resume_on(",
    ];
    let source = |name: &str| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join(name);
        std::fs::read_to_string(path).unwrap()
    };
    let code = |text: &str| -> Vec<String> {
        text.lines()
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.starts_with("//"))
            .collect()
    };
    let mut checked = 0;
    for name in ["channels_requests.rs", "channels_resume.rs"] {
        let lines = code(&source(name));
        for (at, line) in lines.iter().enumerate() {
            if !(line.contains("self.admit_write(") || line.contains("self.admit_opened(")) {
                continue;
            }
            let write = lines[at + 1..]
                .iter()
                .position(|next| WRITES.iter().any(|token| next.contains(token)))
                .unwrap_or_else(|| panic!("{name}: a check with no write after it: {line}"));
            for between in &lines[at + 1..=at + write] {
                assert!(
                    !between.contains(".await"),
                    "{name}: a registry wait between the last check and the connection hand-off: {between}"
                );
            }
            checked += 1;
        }
    }
    // Lobby, session route, existing channel of a resume, new channel of a start and of a resume.
    assert_eq!(checked, 5, "a check or a write moved: decide it on purpose");
}
