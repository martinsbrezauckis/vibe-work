//! A child published after the Stop took its family: its turns are denied before any of its hooks can pass (finding
//! RR2-F2). The stream publishes the child (`ChildUpserted`) in order with the parent's turn events; while the latest
//! turn the stream showed for the parent is one a Stop ended, the child was spawned by stopped work. The Stop's own
//! family snapshot does not list a child that was not published yet, so without this its late hook proved turn `c1`,
//! met no denied turn and no fence, and passed once the next message had lifted the parent's fence.
//!
//! Also: the stream's latest turn only moves forward, a chat whose stream showed no turn is judged by the store (none
//! known: stopped), and a subagent of a stopped-stream parent is refused until `deny_stopped_child` has judged it,
//! whether it is listed (by the store, a snapshot or a callback) or not.
//!
//! The system is scripted (`script_processes`): the server is a synthetic process.
use super::{HookAdmission, STOPPED_HOOK, script_processes};
use serde_json::{Value, json};
use vw_procmon::{ProcessRef, ProcessState, StartToken};

const TOOLS: [&str; 4] = [
    "mcp_vw.process_start",
    "file_system.bash",
    "mcp_vw.secret_run",
    "mcp_vw.browser_act",
];
const SERVER: ProcessRef = ProcessRef {
    pid: 4242,
    start: StartToken(777),
};
const LATER_SERVER: ProcessRef = ProcessRef {
    pid: 4343,
    start: StartToken(888),
};

fn running(_: ProcessRef) -> ProcessState {
    ProcessState::Running
}

fn later_server_exited(producer: ProcessRef) -> ProcessState {
    if producer == LATER_SERVER {
        ProcessState::Exited
    } else {
        ProcessState::Running
    }
}

/// The parent chat with its turn running and the children the store lists.
fn load(shared: &crate::core::Shared, turn: &str, children: &[&str]) {
    let _ = shared.store.load(
        json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":turn}},
            "turns":[{"id":turn,"status":"in_progress"}],
            "childSessions":children.iter().map(|c| json!({"id":c})).collect::<Vec<_>>(),
            "history":[]}),
        vw_session::LoadKind::New,
    );
}

/// The stream shows `turn` of the parent: the store holds it after the parent's earlier turn (the store's order of the
/// turns is what a later one is told by), then the event is observed.
fn stream_shows(shared: &crate::core::Shared, turn: &str) {
    let children = shared
        .store
        .view("s")
        .map_or_else(|| json!([]), |view| view.state["childSessions"].clone());
    let mut turns = vec![];
    if turn != "t1" {
        turns.push(json!({"id":"t1","status":"interrupted"}));
    }
    turns.push(json!({"id":turn,"status":"in_progress"}));
    let _ = shared.store.load(
        json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":turn}},
            "turns":turns,"childSessions":children,"history":[]}),
        vw_session::LoadKind::New,
    );
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":turn,"status":"in_progress"}),
        },
    );
}

/// The stream publishes child `id` running `turn` (no turn: the row names none).
fn publish(shared: &crate::core::Shared, id: &str, turn: Option<&str>) {
    let status = turn.map_or(
        json!({"type":"running"}),
        |turn| json!({"type":"running","activeTurnId":turn}),
    );
    super::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":id,"name":id,"agentType":"explore","status":status}),
        },
    );
}

/// The person's Stop of the parent alone (the child is not published yet), then Vibe accepts the next message T2.
fn stop_then_accept_t2(shared: &crate::core::Shared) {
    super::stopped(shared, "s");
    super::aim(shared, "s", Some("t1"));
    super::finished(shared, &["s".to_owned()], true);
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
}

fn hook(source: &str, tool: &str, turn: &str) -> Value {
    json!({"session_id":source,"parent_session_id":"s","tool_call_id":"call","tool_name":tool,
        "tool_input":{"command":"echo hi"},
        "vw_hook_turn":{"turnId":turn,"pid":SERVER.pid,"startToken":SERVER.start.0}})
}

async fn refused(shared: &crate::core::Shared, source: &str, tool: &str, turn: &str) -> bool {
    HookAdmission::admit(shared, source, "s", &hook(source, tool, turn))
        .await
        .err()
        .as_deref()
        == Some(STOPPED_HOOK)
}

async fn admitted(shared: &crate::core::Shared, source: &str, tool: &str, turn: &str) -> bool {
    HookAdmission::admit(shared, source, "s", &hook(source, tool, turn))
        .await
        .is_ok()
}

/// C1 is published after the Stop and after the next message was accepted (the stream has not shown T2 yet).
#[tokio::test]
async fn a_child_published_after_the_stop_cannot_pass_a_late_hook_for_any_tool() {
    let core = crate::offline_core::start("stops-hook-child-late").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    // The ordering of the finding: C1 is published only now, after the Stop and the lift.
    load(shared, "t1", &["c1chat"]);
    publish(shared, "c1chat", Some("c1"));
    for tool in TOOLS {
        assert!(
            refused(shared, "c1chat", tool, "c1").await,
            "late {tool} of C1"
        );
    }
    assert_eq!(super::denied_for_test(shared, "c1chat"), ["c1"]);
    core.shutdown().await;
}

/// A hook of that child that outruns its publication is refused too: the child is not in the family yet and the stream
/// still shows only the stopped turn.
#[tokio::test]
async fn a_late_child_hook_that_outruns_its_publication_is_refused() {
    let core = crate::offline_core::start("stops-hook-child-unpublished").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    for tool in TOOLS {
        assert!(
            refused(shared, "c1chat", tool, "c1").await,
            "unpublished {tool}"
        );
    }
    core.shutdown().await;
}

/// A child whose row names no turn is fenced until the person's next message, whatever turn its hook claims.
#[tokio::test]
async fn a_child_published_with_no_turn_to_deny_is_fenced() {
    let core = crate::offline_core::start("stops-hook-child-fence").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    load(shared, "t1", &["c9"]);
    publish(shared, "c9", None);
    for tool in TOOLS {
        assert!(
            refused(shared, "c9", tool, "anything").await,
            "fenced {tool}"
        );
    }
    // A later accepted parent message must not erase the only protection of an unnamed child.
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"later"}]}),
        &json!({"turn":{"id":"t3"}}),
    );
    for tool in TOOLS {
        assert!(
            refused(shared, "c9", tool, "anything").await,
            "unnamed child still fenced after T3: {tool}"
        );
    }
    core.shutdown().await;
}

/// T0 was observed, but T1's stream event lags its store row and the Stop that denied it.
/// C1 cannot be judged as T2's child until the stream itself has shown a turn after T1.
#[tokio::test]
async fn an_older_stream_turn_cannot_hide_a_newer_denied_turn_from_a_child() {
    let core = crate::offline_core::start("stops-hook-child-stream-lag").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    let _ = shared.store.load(
        json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t0"}},
            "history":[],"turns":[{"id":"t0","status":"in_progress"}],"childSessions":[]}),
        vw_session::LoadKind::New,
    );
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t0","status":"in_progress"}),
        },
    );
    let _ = shared.store.load(
        json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t1"}},
            "history":[],"turns":[{"id":"t0","status":"completed"},
                {"id":"t1","status":"in_progress"}],"childSessions":[{"id":"c1chat"}]}),
        vw_session::LoadKind::New,
    );
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"t1"}]}),
        &json!({"turn":{"id":"t1"}}),
    );
    stop_then_accept_t2(shared);
    assert!(refused(shared, "c1chat", "mcp_vw.browser_act", "c1").await);
    publish(shared, "c1chat", Some("c1"));
    for tool in TOOLS {
        assert!(refused(shared, "c1chat", tool, "c1").await, "lagged {tool}");
    }
    core.shutdown().await;
}

/// A child of the turn that started after the Stop is not touched, published before or after its hook.
#[tokio::test]
async fn a_child_of_the_next_turn_keeps_its_hooks() {
    let core = crate::offline_core::start("stops-hook-child-next-turn").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    // The stream shows T2; T2 spawns C2.
    load(shared, "t2", &["c2chat"]);
    stream_shows(shared, "t2");
    publish(shared, "c2chat", Some("c2"));
    for tool in TOOLS {
        assert!(admitted(shared, "c2chat", tool, "c2").await, "{tool} of C2");
    }
    assert_eq!(
        super::denied_for_test(shared, "c2chat"),
        Vec::<String>::new()
    );
    // A child that is not listed yet, once T2 shows in the stream, is not held either.
    for tool in TOOLS {
        assert!(
            admitted(shared, "c3chat", tool, "c3").await,
            "unpublished {tool} of T2"
        );
    }
    core.shutdown().await;
}

/// A late event of the stopped turn does not move the stream back to it.
#[tokio::test]
async fn a_late_event_of_the_stopped_turn_does_not_make_the_next_turns_child_stopped() {
    let core = crate::offline_core::start("stops-hook-child-late-event").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    stream_shows(shared, "t2");
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t1","status":"interrupted"}),
        },
    );
    load(shared, "t2", &["c2chat"]);
    publish(shared, "c2chat", Some("c2"));
    assert!(admitted(shared, "c2chat", "mcp_vw.process_start", "c2").await);
    core.shutdown().await;
}

/// An event of an older turn must not move the stream's latest turn back and so hide that it is a stopped turn.
#[tokio::test]
async fn a_late_event_of_an_older_turn_does_not_move_the_stream_back() {
    let core = crate::offline_core::start("stops-hook-child-drift").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    // The store orders T0 before the stopped T1; replays of T0 and of T1 itself arrive late, T0 once running again.
    let _ = shared.store.load(
        json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":"t1"}},
            "turns":[{"id":"t0","status":"completed"},{"id":"t1","status":"in_progress"}],
            "childSessions":[{"id":"c1chat"}],"history":[]}),
        vw_session::LoadKind::New,
    );
    for (turn, status) in [
        ("t0", "completed"),
        ("t0", "in_progress"),
        ("t1", "interrupted"),
    ] {
        super::observe(
            shared,
            &vw_session::Change::TurnUpserted {
                session_id: "s".into(),
                turn: json!({"id":turn,"status":status}),
            },
        );
    }
    publish(shared, "c1chat", Some("c1"));
    for tool in TOOLS {
        assert!(
            refused(shared, "c1chat", tool, "c1").await,
            "late {tool} of C1"
        );
    }
    core.shutdown().await;
}

/// A chat whose stream showed no turn is judged by the store's newest turn; no turn known counts as stopped.
#[tokio::test]
async fn with_no_turn_in_the_stream_the_store_decides_and_nothing_known_is_stopped() {
    let core = crate::offline_core::start("stops-hook-child-no-stream-turn").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    // No turn event was observed but an old, ended turn's. The Stop denies T1; the store still shows it.
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t0","status":"completed"}),
        },
    );
    stop_then_accept_t2(shared);
    load(shared, "t1", &["c1chat"]);
    publish(shared, "c1chat", Some("c1"));
    assert!(
        refused(shared, "c1chat", "mcp_vw.process_start", "c1").await,
        "store shows T1"
    );
    // The store shows T2 running (no stream turn yet): a child published now is not judged stopped.
    load(shared, "t2", &["c2chat"]);
    publish(shared, "c2chat", Some("c2"));
    assert!(
        admitted(shared, "c2chat", "mcp_vw.process_start", "c2").await,
        "store shows T2"
    );
    // No session at all in the store while a Stop is remembered: fail closed.
    super::deny_for_test(shared, "ghost", "g1", None);
    super::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "ghost".into(),
            child: json!({"id":"gc","status":{"type":"running","activeTurnId":"gc1"}}),
        },
    );
    assert_eq!(super::denied_for_test(shared, "gc"), ["gc1"]);
    core.shutdown().await;
}

/// A child the store already lists (it became visible before the stream's publication was judged) is not judged by being
/// listed: it is refused until `deny_stopped_child` has run for it, and then by its denied turn.
#[tokio::test]
async fn a_listed_child_is_refused_until_its_publication_has_been_judged() {
    let core = crate::offline_core::start("stops-hook-child-listed").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    // The store lists C1 already; the stream's ChildUpserted for it has not reached the stop state yet.
    load(shared, "t1", &["c1chat"]);
    for tool in TOOLS {
        assert!(
            refused(shared, "c1chat", tool, "c1").await,
            "listed but unjudged {tool}"
        );
    }
    publish(shared, "c1chat", Some("c1"));
    for tool in TOOLS {
        assert!(
            refused(shared, "c1chat", tool, "c1").await,
            "judged, denied turn {tool}"
        );
    }
    // Once T2 shows in the stream the child's own later turn is judged as T2's (a listed, judged child).
    stream_shows(shared, "t2");
    assert!(admitted(shared, "c1chat", "mcp_vw.process_start", "c1-next").await);
    core.shutdown().await;
}

/// A snapshot of the parent that lists a child (`Replaced`) judges it like its publication.
#[tokio::test]
async fn a_child_listed_by_a_snapshot_of_the_parent_is_judged() {
    let core = crate::offline_core::start("stops-hook-child-snapshot").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    let _ = shared.store.load(
        json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":"t1"}},
            "turns":[{"id":"t1","status":"in_progress"}],
            "childSessions":[{"id":"c1chat","name":"c","agentType":"explore",
                "status":{"type":"running","activeTurnId":"c1"}}],
            "history":[]}),
        vw_session::LoadKind::New,
    );
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    super::observe(
        shared,
        &vw_session::Change::Replaced {
            session_id: "s".into(),
        },
    );
    assert_eq!(super::denied_for_test(shared, "c1chat"), ["c1"]);
    for tool in TOOLS {
        assert!(
            refused(shared, "c1chat", tool, "c1").await,
            "late {tool} of C1"
        );
    }
    core.shutdown().await;
}

/// A subagent named only by its approval card on the parent's channel (no row yet) is judged when the callback opens.
#[tokio::test]
async fn a_child_named_only_by_a_callback_is_judged_when_it_opens() {
    let core = crate::offline_core::start("stops-hook-child-callback").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    let (client, _server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("s", conn, (0, 1));
    stop_then_accept_t2(shared);
    shared
        .gate
        .register_callback(
            &json!({"callback":{"id":"card","callbackId":"card","sessionId":"cbchat",
            "detail":{"kind":"approval","effect":{"toolName":"file_system.bash",
                "input":{"command":"pwd"}}}}}),
        )
        .unwrap();
    shared.channels.note_callback("cbchat", "card", 1);
    super::observe(
        shared,
        &vw_session::Change::CallbacksChanged {
            session_id: "s".into(),
            open_callback_ids: vec!["card".into()],
        },
    );
    for tool in TOOLS {
        assert!(
            refused(shared, "cbchat", tool, "c1").await,
            "late {tool} of the callback's subagent"
        );
    }
    core.shutdown().await;
}

/// The stream publishes child `id` with this row status.
fn publish_status(shared: &crate::core::Shared, id: &str, status: &Value) {
    super::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":id,"name":id,"agentType":"explore","status":status}),
        },
    );
}

/// A child's session in the store: running nothing (`turns` all ended) or `turn` in progress.
fn store_child(shared: &crate::core::Shared, id: &str, in_progress: Option<&str>) {
    let turns = in_progress.map_or_else(
        || json!([{"id":"c0","status":"completed"}]),
        |turn| json!([{"id":turn,"status":"in_progress"}]),
    );
    let _ = shared.store.load(
        json!({"session":{"id":id,"harness":"unified","cwd":"/w",
                "status":{"type": if in_progress.is_some() {"running"} else {"idle"}}},
            "turns":turns,"history":[]}),
        vw_session::LoadKind::New,
    );
}

/// With no turn to name, an idle projection does not prove that the stopped child's delayed hook is gone.
#[tokio::test]
async fn a_child_with_no_nameable_turn_stays_fenced_through_an_idle_projection() {
    let core = crate::offline_core::start("stops-hook-child-unsettled").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    load(
        shared,
        "t1",
        &["cunknown", "cidle-unheld", "cidle", "cbusy"],
    );
    // A row that says nothing useful, and an idle row the store does not hold: no turn can be denied by ID.
    publish_status(shared, "cunknown", &json!({"type":"waiting"}));
    publish_status(shared, "cidle-unheld", &json!({"type":"idle"}));
    // An idle row and a completed store turn still leave an older unnamed stopped hook in transit.
    store_child(shared, "cidle", None);
    publish_status(shared, "cidle", &json!({"type":"idle"}));
    // An idle row while the store shows a turn in progress: that turn is named and denied.
    store_child(shared, "cbusy", Some("cb1"));
    publish_status(shared, "cbusy", &json!({"type":"idle"}));
    for tool in TOOLS {
        assert!(
            refused(shared, "cunknown", tool, "x").await,
            "unknown row fenced {tool}"
        );
        assert!(
            refused(shared, "cidle-unheld", tool, "x").await,
            "idle but not held fenced {tool}"
        );
        assert!(
            refused(shared, "cbusy", tool, "cb1").await,
            "the store's running turn denied {tool}"
        );
        assert!(
            refused(shared, "cidle", tool, "c0").await,
            "idle projection keeps the unnamed child fenced {tool}"
        );
    }
    assert_eq!(super::denied_for_test(shared, "cbusy"), ["cb1"]);
    core.shutdown().await;
}

/// A completed or interrupted store turn does not prove that its pre-tool hook cannot arrive late.
#[tokio::test]
async fn an_idle_child_with_an_ended_store_turn_keeps_its_unnamed_stop_denial() {
    for ended in ["completed", "interrupted"] {
        let core = crate::offline_core::start(&format!("stops-child-idle-{ended}")).await;
        let shared = &core.shared;
        script_processes(shared, Some(SERVER), running);
        load(shared, "t1", &[]);
        stream_shows(shared, "t1");
        stop_then_accept_t2(shared);
        load(shared, "t1", &["c1chat"]);
        publish(shared, "c1chat", None);
        let _ = shared.store.load(
            json!({"session":{"id":"c1chat","harness":"unified","cwd":"/w",
                    "status":{"type":"idle"}},
                "turns":[{"id":"c1","status":ended}],"history":[]}),
            vw_session::LoadKind::New,
        );
        publish_status(shared, "c1chat", &json!({"type":"idle"}));
        for tool in TOOLS {
            assert!(
                refused(shared, "c1chat", tool, "c1").await,
                "late {tool} from idle {ended} child"
            );
        }
        // Store order now proves C1 started during stopped T1, before the next parent turn T2.
        let _ = shared.store.load(
            json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                    "status":{"type":"running","activeTurnId":"t2"}},
                "turns":[{"id":"t1","status":"interrupted","startedAt":1,"completedAt":20},
                    {"id":"t2","status":"in_progress","startedAt":25}],
                "childSessions":[{"id":"c1chat"}],"history":[]}),
            vw_session::LoadKind::New,
        );
        let _ = shared.store.load(
            json!({"session":{"id":"c1chat","harness":"unified","cwd":"/w",
                    "status":{"type":"idle"}},
                "turns":[{"id":"c1","status":ended,"startedAt":10,"completedAt":20}],
                "history":[]}),
            vw_session::LoadKind::New,
        );
        // Once the stopped C1 ID is proven, its denial persists after the broad fence lifts.
        publish_status(
            shared,
            "c1chat",
            &json!({"type":"running","activeTurnId":"c1"}),
        );
        assert_eq!(super::denied_for_test(shared, "c1chat"), ["c1"]);
        assert!(!super::hook_fenced(shared, "c1chat"));
        assert!(refused(shared, "c1chat", "mcp_vw.browser_act", "c1").await);
        core.shutdown().await;
    }
}

/// A later C2 in the same child session cannot stand in for C1, whose hook was stopped but unnamed.
#[tokio::test]
async fn a_reused_child_keeps_c1_fenced_until_history_identifies_it() {
    let core = crate::offline_core::start("stops-child-reused-unresolved").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    load(shared, "t1", &["c1chat"]);
    publish(shared, "c1chat", None);
    let _ = shared.store.load(
        json!({"session":{"id":"c1chat","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":"c2"}},
            "turns":[{"id":"c1","status":"interrupted","startedAt":10,"completedAt":20},
                {"id":"c2","status":"in_progress","startedAt":30}],"history":[]}),
        vw_session::LoadKind::New,
    );
    publish(shared, "c1chat", Some("c2"));
    super::observe(
        shared,
        &vw_session::Change::Replaced {
            session_id: "s".into(),
        },
    );
    assert!(refused(shared, "c1chat", "mcp_vw.process_start", "c1").await);
    assert!(refused(shared, "c1chat", "mcp_vw.browser_act", "c2").await);
    // The parent's stopped T1 completion makes C1, rather than newly active C2, identifiable.
    script_processes(shared, Some(LATER_SERVER), running);
    let _ = shared.store.load(
        json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":"t2"}},
            "turns":[{"id":"t1","status":"interrupted","startedAt":1,"completedAt":20},
                {"id":"t2","status":"in_progress","startedAt":25}],
            "childSessions":[{"id":"c1chat"}],"history":[]}),
        vw_session::LoadKind::New,
    );
    publish(shared, "c1chat", Some("c2"));
    assert_eq!(super::denied_for_test(shared, "c1chat"), ["c1"]);
    assert!(!super::hook_fenced(shared, "c1chat"));
    // The later server exits; C1's original producer is still running and its late hook remains denied.
    script_processes(shared, Some(SERVER), later_server_exited);
    assert!(refused(shared, "c1chat", "mcp_vw.browser_act", "c1").await);
    publish(shared, "c1chat", Some("c2"));
    assert!(admitted(shared, "c1chat", "mcp_vw.process_start", "c2").await);
    stream_shows(shared, "t2");
    assert!(admitted(shared, "c1chat", "mcp_vw.process_start", "c2").await);
    core.shutdown().await;
}

/// A later row naming C2 is not evidence that the earlier unnamed stopped C1 was C2.
#[tokio::test]
async fn a_sole_newer_child_turn_cannot_clear_an_unnamed_older_stop() {
    let core = crate::offline_core::start("stops-child-sole-newer").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    load(shared, "t1", &["c1chat"]);
    publish(shared, "c1chat", None);
    // The store now retains only C2; it supplies no proof of C1's identity or death.
    store_child(shared, "c1chat", Some("c2"));
    publish(shared, "c1chat", Some("c2"));
    assert!(refused(shared, "c1chat", "mcp_vw.browser_act", "c1").await);
    assert!(refused(shared, "c1chat", "mcp_vw.process_start", "c2").await);
    core.shutdown().await;
}

/// A first visible child row may already have advanced past the stopped turn in its store.
#[tokio::test]
async fn a_first_child_row_naming_c2_keeps_older_c1_unresolved() {
    let core = crate::offline_core::start("stops-child-first-row-c2").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    load(shared, "t1", &["c1chat"]);
    let _ = shared.store.load(
        json!({"session":{"id":"c1chat","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":"c2"}},
            "turns":[{"id":"c1","status":"interrupted"},
                {"id":"c2","status":"in_progress"}],"history":[]}),
        vw_session::LoadKind::New,
    );
    publish(shared, "c1chat", Some("c2"));
    assert!(refused(shared, "c1chat", "mcp_vw.browser_act", "c1").await);
    assert!(refused(shared, "c1chat", "mcp_vw.process_start", "c2").await);
    core.shutdown().await;
}

/// A session removal is a conclusive boundary; a later use of that ID has no unresolved old hook.
#[tokio::test]
async fn an_unnamed_child_fence_ends_after_its_session_is_removed() {
    let core = crate::offline_core::start("stops-child-removed-unresolved").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    load(shared, "t1", &["c1chat"]);
    publish(shared, "c1chat", None);
    store_child(shared, "c1chat", None);
    assert!(refused(shared, "c1chat", "mcp_vw.process_start", "c2").await);
    let _ = shared.store.remove("c1chat");
    super::observe(
        shared,
        &vw_session::Change::Removed {
            session_id: "c1chat".into(),
        },
    );
    assert!(!super::hook_fenced(shared, "c1chat"));
    stream_shows(shared, "t2");
    assert!(admitted(shared, "c1chat", "mcp_vw.process_start", "c2").await);
    core.shutdown().await;
}

/// Removing an imported source alias is not removal of the canonical stopped child session.
#[tokio::test]
async fn removing_an_import_alias_keeps_the_canonical_child_fenced() {
    let core = crate::offline_core::start("stops-child-import-alias-removed").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    load(shared, "t1", &["c1chat"]);
    publish(shared, "c1chat", None);
    store_child(shared, "c1chat", None);
    shared.channels.imported_as("old-child", "c1chat");
    stream_shows(shared, "t2");
    super::observe(
        shared,
        &vw_session::Change::Removed {
            session_id: "old-child".into(),
        },
    );
    assert!(refused(shared, "c1chat", "mcp_vw.browser_act", "c1").await);
    assert!(refused(shared, "c1chat", "mcp_vw.process_start", "c2").await);
    core.shutdown().await;
}

/// A judgment made under an earlier Stop of the owner does not carry over to a later Stop: after the second Stop the
/// child's hook of a turn the second Stop did not know is refused until the child is judged again.
#[tokio::test]
async fn a_judgment_made_before_a_later_stop_of_the_owner_does_not_carry_over() {
    let core = crate::offline_core::start("stops-hook-child-second-stop").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, "t1", &[]);
    stream_shows(shared, "t1");
    stop_then_accept_t2(shared);
    // C is published after the first Stop: judged under it, its turn C1 denied.
    load(shared, "t1", &["cchat"]);
    publish(shared, "cchat", Some("c1"));
    // The next turn T2 shows in the stream; the person stops it too, and T3 is accepted.
    stream_shows(shared, "t2");
    super::stopped(shared, "s");
    super::aim(shared, "s", Some("t2"));
    super::finished(shared, &["s".to_owned()], true);
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"again"}]}),
        &json!({"turn":{"id":"t3"}}),
    );
    // C's turn C2 (T2's work) was not known to the second Stop: its late hook must not ride the old judgment.
    for tool in TOOLS {
        assert!(
            refused(shared, "cchat", tool, "c2").await,
            "late {tool} of C2 after the second Stop"
        );
    }
    // Judged again under the second Stop, its turn is named and denied.
    publish(shared, "cchat", Some("c2"));
    for tool in TOOLS {
        assert!(
            refused(shared, "cchat", tool, "c2").await,
            "judged again, denied {tool}"
        );
    }
    core.shutdown().await;
}
