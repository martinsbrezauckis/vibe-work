//! The MCP tool-receipt hook route refuses a late hook of a child that was published after the Stop took its family,
//! browser receipt included (see `stops_hook_child_tests.rs` for the native route and the other orderings).
use crate::stops::script_processes;
use serde_json::{Value, json};
use vw_procmon::{ProcessRef, ProcessState, StartToken};

const SERVER: ProcessRef = ProcessRef {
    pid: 4242,
    start: StartToken(777),
};

fn running(_: ProcessRef) -> ProcessState {
    ProcessState::Running
}

fn late_hook(tool: &str) -> Value {
    json!({"session_id":"c1chat","parent_session_id":"s","tool_call_id":"call","tool_name":tool,
        "tool_input":{"action":"navigate","url":"http://localhost/"},
        "vw_hook_turn":{"turnId":"c1","pid":SERVER.pid,"startToken":SERVER.start.0}})
}

fn load(shared: &crate::core::Shared, children: &[&str]) {
    let _ = shared.store.load(
        json!({"session":{"id":"s","harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":"t1"}},
            "turns":[{"id":"t1","status":"in_progress"}],
            "childSessions":children.iter().map(|c| json!({"id":c})).collect::<Vec<_>>(),
            "history":[]}),
        vw_session::LoadKind::New,
    );
}

#[tokio::test]
async fn a_child_published_after_the_stop_gets_no_receipt_for_a_late_hook() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    script_processes(shared, Some(SERVER), running);
    load(shared, &[]);
    crate::stops::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t1","status":"in_progress"}),
        },
    );
    crate::stops::stopped(shared, "s");
    crate::stops::aim(shared, "s", Some("t1"));
    crate::stops::finished(shared, &["s".to_owned()], true);
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    // C1 is published only now: after the Stop and after the next message lifted the parent's fence.
    load(shared, &["c1chat"]);
    crate::stops::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c1chat","name":"c","agentType":"explore",
                "status":{"type":"running","activeTurnId":"c1"}}),
        },
    );
    for tool in [
        "mcp_vw.browser_act",
        "mcp_vw.process_start",
        "mcp_vw.secret_run",
    ] {
        assert_eq!(
            super::server::hook_receipt(shared, &late_hook(tool))
                .await
                .err()
                .as_deref(),
            Some(crate::stops::STOPPED_HOOK),
            "late {tool} of C1"
        );
    }
    f.finish().await;
}

#[tokio::test]
async fn an_unnamed_stopped_child_gets_no_receipt_after_a_later_parent_send() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("s")
        .unwrap();
    script_processes(shared, Some(SERVER), running);
    load(shared, &[]);
    crate::stops::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t1","status":"in_progress"}),
        },
    );
    crate::stops::stopped(shared, "s");
    crate::stops::aim(shared, "s", Some("t1"));
    crate::stops::finished(shared, &["s".into()], true);
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    load(shared, &["c1chat"]);
    crate::stops::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c1chat","name":"c","agentType":"explore",
                "status":{"type":"running"}}),
        },
    );
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"later"}]}),
        &json!({"turn":{"id":"t3"}}),
    );
    for tool in ["mcp_vw.browser_act", "mcp_vw.process_start"] {
        assert_eq!(
            super::server::hook_receipt(shared, &late_hook(tool))
                .await
                .err()
                .as_deref(),
            Some(crate::stops::STOPPED_HOOK),
            "unnamed C1 must remain denied after T3: {tool}",
        );
    }
    f.finish().await;
}

#[tokio::test]
async fn a_later_named_child_turn_cannot_get_a_browser_receipt_for_unresolved_c1() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("s")
        .unwrap();
    script_processes(shared, Some(SERVER), running);
    load(shared, &[]);
    crate::stops::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t1","status":"in_progress"}),
        },
    );
    crate::stops::stopped(shared, "s");
    crate::stops::aim(shared, "s", Some("t1"));
    crate::stops::finished(shared, &["s".into()], true);
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    load(shared, &["c1chat"]);
    crate::stops::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c1chat","name":"c","agentType":"explore",
            "status":{"type":"running"}}),
        },
    );
    let _ = shared.store.load(
        json!({"session":{"id":"c1chat","harness":"unified","cwd":"/w",
            "status":{"type":"running","activeTurnId":"c2"}},
        "turns":[{"id":"c1","status":"interrupted","startedAt":10,"completedAt":20},
            {"id":"c2","status":"in_progress","startedAt":30}],"history":[]}),
        vw_session::LoadKind::New,
    );
    crate::stops::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c1chat","name":"c","agentType":"explore",
            "status":{"type":"running","activeTurnId":"c2"}}),
        },
    );
    for turn in ["c1", "c2"] {
        let mut hook = late_hook("mcp_vw.browser_act");
        hook["vw_hook_turn"]["turnId"] = json!(turn);
        assert_eq!(
            super::server::hook_receipt(shared, &hook)
                .await
                .err()
                .as_deref(),
            Some(crate::stops::STOPPED_HOOK),
            "browser receipt for {turn}"
        );
    }
    f.finish().await;
}

/// T2 has reopened the parent, but an idle projection of C1 does not authorize its delayed browser act.
#[tokio::test]
async fn an_idle_unnamed_stopped_child_gets_no_late_browser_receipt_after_t2() {
    for ended in ["completed", "interrupted"] {
        let f = crate::feature_test_core::Fixture::new().await;
        let shared = &f.core.shared;
        shared
            .agent_tools
            .as_ref()
            .unwrap()
            .table
            .for_session("s")
            .unwrap();
        script_processes(shared, Some(SERVER), running);
        load(shared, &[]);
        crate::stops::observe(
            shared,
            &vw_session::Change::TurnUpserted {
                session_id: "s".into(),
                turn: json!({"id":"t1","status":"in_progress"}),
            },
        );
        crate::stops::stopped(shared, "s");
        crate::stops::aim(shared, "s", Some("t1"));
        crate::stops::finished(shared, &["s".into()], true);
        crate::stops::sent(
            shared,
            None,
            crate::stops::generation(shared, "s"),
            "turn/start",
            &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
            &json!({"turn":{"id":"t2"}}),
        );
        load(shared, &["c1chat"]);
        crate::stops::observe(
            shared,
            &vw_session::Change::ChildUpserted {
                session_id: "s".into(),
                child: json!({"id":"c1chat","name":"c","agentType":"explore",
                    "status":{"type":"running"}}),
            },
        );
        let _ = shared.store.load(
            json!({"session":{"id":"c1chat","harness":"unified","cwd":"/w",
                    "status":{"type":"idle"}},
                "turns":[{"id":"c1","status":ended}],"history":[]}),
            vw_session::LoadKind::New,
        );
        crate::stops::observe(
            shared,
            &vw_session::Change::ChildUpserted {
                session_id: "s".into(),
                child: json!({"id":"c1chat","name":"c","agentType":"explore",
                    "status":{"type":"idle"}}),
            },
        );
        for tool in ["mcp_vw.browser_act", "mcp_vw.process_start"] {
            assert_eq!(
                super::server::hook_receipt(shared, &late_hook(tool))
                    .await
                    .err()
                    .as_deref(),
                Some(crate::stops::STOPPED_HOOK),
                "idle {ended} child must not receive a late {tool} receipt after T2",
            );
        }
        f.finish().await;
    }
}

#[tokio::test]
async fn a_lagging_parent_turn_event_cannot_issue_a_child_browser_receipt() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    script_processes(shared, Some(SERVER), running);
    shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("s")
        .unwrap();
    let _ = shared.store.load(
        json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t0"}},
            "history":[],"turns":[{"id":"t0","status":"in_progress"}],"childSessions":[]}),
        vw_session::LoadKind::New,
    );
    crate::stops::observe(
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
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"t1"}]}),
        &json!({"turn":{"id":"t1"}}),
    );
    crate::stops::stopped(shared, "s");
    crate::stops::aim(shared, "s", Some("t1"));
    crate::stops::finished(shared, &["s".into()], true);
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    crate::stops::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c1chat","name":"c","agentType":"explore",
                "status":{"type":"running","activeTurnId":"c1"}}),
        },
    );
    assert_eq!(
        super::server::hook_receipt(shared, &late_hook("mcp_vw.browser_act"))
            .await
            .err()
            .as_deref(),
        Some(crate::stops::STOPPED_HOOK),
    );
    f.finish().await;
}

#[tokio::test]
async fn a_second_stopped_owner_turn_denies_c2_browser_receipt_when_c1_resolves() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("s")
        .unwrap();
    script_processes(shared, Some(SERVER), running);
    load(shared, &[]);
    crate::stops::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t1","status":"in_progress"}),
        },
    );
    crate::stops::stopped(shared, "s");
    crate::stops::aim(shared, "s", Some("t1"));
    crate::stops::finished(shared, &["s".into()], true);
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    load(shared, &["c1chat"]);
    crate::stops::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c1chat","status":{"type":"running"}}),
        },
    );
    let _ = shared.store.load(json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t2"}},
        "history":[],"turns":[{"id":"t1","status":"interrupted"},{"id":"t2","status":"in_progress"}],
        "childSessions":[{"id":"c1chat"}]}), vw_session::LoadKind::New);
    crate::stops::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t2","status":"in_progress"}),
        },
    );
    for id in ["s", "c1chat"] {
        crate::stops::stopped(shared, id);
    }
    crate::stops::aim(shared, "s", Some("t2"));
    crate::stops::finished(shared, &["s".into(), "c1chat".into()], true);
    let _ = shared.store.load(
        json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t2"}},
        "history":[],"turns":[{"id":"t1","status":"interrupted","startedAt":1,"completedAt":20},
            {"id":"t2","status":"interrupted","startedAt":25,"completedAt":40}],
        "childSessions":[{"id":"c1chat"}]}),
        vw_session::LoadKind::New,
    );
    let _ = shared.store.load(
        json!({"session":{"id":"c1chat","status":{"type":"running","activeTurnId":"c2"}},
        "history":[],"turns":[{"id":"c1","status":"interrupted","startedAt":10,"completedAt":20},
            {"id":"c2","status":"in_progress","startedAt":30}]}),
        vw_session::LoadKind::New,
    );
    crate::stops::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c1chat","status":{"type":"running","activeTurnId":"c2"}}),
        },
    );
    crate::stops::sent(
        shared,
        None,
        crate::stops::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"again"}]}),
        &json!({"turn":{"id":"t3"}}),
    );
    let mut hook = late_hook("mcp_vw.browser_act");
    hook["vw_hook_turn"]["turnId"] = json!("c2");
    assert_eq!(
        super::server::hook_receipt(shared, &hook)
            .await
            .err()
            .as_deref(),
        Some(crate::stops::STOPPED_HOOK)
    );
    f.finish().await;
}
