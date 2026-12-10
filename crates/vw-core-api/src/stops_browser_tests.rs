//! The person's accepted next message ends a Stop for the built-in browser too. A chat reopened after its Stop stops
//! the interrupted turn again (`interrupted_send::stop_recovered`) after the message's early `browser::turn_started`,
//! so the browser stayed stopped and the agent's first browser action of the next turn was refused with the Stop text
//! until Resume. The stopped turn's own late calls stay refused until the message is accepted.
//!
//! PREDICT (red before the fix): after the accepted message the chat and its tab still read stopped.
use serde_json::json;
use std::sync::Arc;
use vw_preview::{
    ConsoleEntry, EngineFuture, HistoryStep, MountId, MountSpec, Placement, PreviewEngine,
    PreviewHooks, Storage,
};
use vw_procmon::{ProcessRef, ProcessState, StartToken};

struct EmptyBrowserEngine;
impl PreviewEngine for EmptyBrowserEngine {
    fn attach(&self, _: Arc<dyn PreviewHooks>) {}
    fn mount(&self, _: MountSpec) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn navigate(&self, _: &MountId, _: url::Url) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn history(&self, _: &MountId, _: HistoryStep) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn place(&self, _: &MountId, _: Option<Placement>) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn close(&self, _: &MountId) -> EngineFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn screenshot(&self, _: &MountId) -> EngineFuture<'_, Vec<u8>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn drain_console(&self, _: &MountId) -> EngineFuture<'_, Vec<ConsoleEntry>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn wipe(&self, _: &Storage) -> EngineFuture<'_, Vec<std::path::PathBuf>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

async fn chat_with_a_tab(name: &str, children: &[&str]) -> (crate::Core, String) {
    let core = crate::offline_core::start_with(name, |config, root| {
        config.preview = Some(crate::PreviewSetup {
            engine: Arc::new(EmptyBrowserEngine),
            config: vw_preview::PreviewConfig::new(root.join("preview")),
            guard: None,
        });
    })
    .await;
    let _ = core
        .shared
        .store
        .load(
            json!({
                "session":{"id":"s","status":{"type":"running","activeTurnId":"t1"}},
                "history":[],"turns":[{"id":"t1","status":"in_progress"}],
                "childSessions": children.iter().map(|c| json!({"id": c})).collect::<Vec<_>>()
            }),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let page = core
        .shared
        .preview
        .as_ref()
        .unwrap()
        .service
        .create_web_tab("s")
        .unwrap();
    (core, page)
}

fn stopped(core: &crate::Core, key: &str) -> bool {
    core.shared
        .preview
        .as_ref()
        .unwrap()
        .browser
        .sessions()
        .stopped(key)
}

#[tokio::test]
async fn the_accepted_next_message_lifts_the_built_in_browsers_stop_of_a_reopened_chat() {
    let (core, page) = chat_with_a_tab("stops-browser-next-message", &[]).await;
    let shared = &core.shared;
    // The message's early resume, then the reopened chat's recovery stops the interrupted turn again.
    crate::browser::turn_started(shared, "s");
    super::stopped(shared, "s");
    super::aim(shared, "s", Some("t1"));
    super::finished(shared, &["s".to_owned()], true);
    assert!(stopped(&core, "s") && stopped(&core, &page), "Stop holds");
    // The stopped turn's own late event and a turn Vibe reports on its own do not lift the browser's Stop.
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t1","status":"interrupted"}),
        },
    );
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"runtime-turn","status":"in_progress"}),
        },
    );
    assert!(
        stopped(&core, "s") && stopped(&core, &page),
        "refused until the person's message is accepted"
    );
    let at_send = super::generation(shared, "s");
    super::sent(
        shared,
        None,
        at_send,
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"person-next"}}),
    );
    assert!(
        !stopped(&core, "s") && !stopped(&core, &page),
        "the next turn's browser works again"
    );
    core.shutdown().await;
}

#[tokio::test]
async fn a_stop_that_raced_the_send_keeps_the_built_in_browser_stopped() {
    let (core, page) = chat_with_a_tab("stops-browser-raced-send", &[]).await;
    let shared = &core.shared;
    let at_send = super::generation(shared, "s");
    // The person presses Stop after the send was admitted and before Vibe's answer is recorded.
    super::stopped(shared, "s");
    super::aim(shared, "s", Some("t1"));
    super::finished(shared, &["s".to_owned()], true);
    super::sent(
        shared,
        None,
        at_send,
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"person-next"}}),
    );
    assert!(stopped(&core, "s") && stopped(&core, &page));
    core.shutdown().await;
}

/// The parent's accepted message releases the Stop for children reached by that Stop.
#[tokio::test]
async fn an_accepted_next_message_lifts_the_chats_subagent_browser_stop() {
    let (core, page) = chat_with_a_tab("stops-browser-child", &["c"]).await;
    let shared = &core.shared;
    for id in ["s", "c"] {
        super::stopped(shared, id);
    }
    super::aim(shared, "s", Some("t1"));
    super::finished(shared, &["s".into(), "c".into()], true);
    assert!(stopped(&core, "s") && stopped(&core, "c"));
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    assert!(!stopped(&core, "s") && !stopped(&core, &page) && !stopped(&core, "c"));
    core.shutdown().await;
}

/// A retry, an enqueue, and even a start cannot clear a prior Stop before the accepted reply.
#[tokio::test]
async fn browser_start_before_reply_never_lifts_a_stopped_chat() {
    for method in ["turn/start", "turn/retry", "session/turn/enqueue"] {
        let (core, page) = chat_with_a_tab(&format!("stops-browser-early-{method}"), &[]).await;
        let shared = &core.shared;
        super::stopped(shared, "s");
        super::aim(shared, "s", Some("t1"));
        super::finished(shared, &["s".into()], true);
        let _ = shared.store.load(
            json!({"session":{"id":"s","status":{"type":"idle"}},
                "history":[],"turns":[{"id":"t1","status":"interrupted"}]}),
            vw_session::LoadKind::New,
        );
        let _ = core.start_browser_turn(method, &json!({"sessionId":"s","expectedTurnId":"t1"}));
        assert!(
            stopped(&core, "s") && stopped(&core, &page),
            "early {method}"
        );
        core.shutdown().await;
    }
}

fn stop(shared: &crate::core::Shared, members: &[&str], turn: &str) {
    for id in members {
        super::stopped(shared, id);
    }
    super::aim(shared, members[0], Some(turn));
    super::finished(
        shared,
        &members
            .iter()
            .map(|id| (*id).to_owned())
            .collect::<Vec<_>>(),
        true,
    );
}

fn accepted(shared: &crate::core::Shared, turn: &str, at_send: u64) -> super::epoch::Lifted {
    super::epoch::record_sent(
        shared,
        None,
        at_send,
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":turn}}),
        None,
    )
}

#[tokio::test]
async fn retry_enqueue_and_queue_resume_do_not_lift_a_browser_stop() {
    for method in [
        "turn/retry",
        "session/turn/enqueue",
        "session/turn/queue/resume",
    ] {
        let (core, page) = chat_with_a_tab(&format!("stops-browser-{method}"), &[]).await;
        let shared = &core.shared;
        stop(shared, &["s"], "t1");
        let _ = shared.store.load(
            json!({"session":{"id":"s","status":{"type":"idle"}},
                "history":[],"turns":[{"id":"t1","status":"interrupted"}]}),
            vw_session::LoadKind::New,
        );
        super::sent(
            shared,
            None,
            super::generation(shared, "s"),
            method,
            &json!({"sessionId":"s","expectedTurnId":"t1"}),
            &json!({"turn":{"id":"t2"}}),
        );
        assert!(stopped(&core, "s") && stopped(&core, &page), "{method}");
        core.shutdown().await;
    }
}

#[tokio::test]
async fn accepted_start_without_a_new_turn_or_with_stale_intent_does_not_lift_stop() {
    let (core, page) = chat_with_a_tab("stops-browser-no-turn", &[]).await;
    let shared = &core.shared;
    stop(shared, &["s"], "t1");
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({}),
    );
    assert!(stopped(&core, "s") && stopped(&core, &page));
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","vwBrowserStopIntentStale":true,
            "message":[{"type":"text","text":"queued before Stop"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    assert!(stopped(&core, "s") && stopped(&core, &page));
    // A replay of the turn Stop ended is not a new message either.
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"replay"}]}),
        &json!({"turn":{"id":"t1"}}),
    );
    assert!(stopped(&core, "s") && stopped(&core, &page));
    core.shutdown().await;
}

#[tokio::test]
async fn later_stop_in_the_gap_wins_over_the_earlier_accepted_message() {
    let (core, page) = chat_with_a_tab("stops-browser-later-stop", &[]).await;
    let shared = &core.shared;
    stop(shared, &["s"], "t1");
    let lifted = accepted(shared, "t2", super::generation(shared, "s"));
    assert_eq!(lifted.len(), 1);
    stop(shared, &["s"], "t2");
    super::epoch::lift_browser_stops(shared, lifted);
    assert!(stopped(&core, "s") && stopped(&core, &page));
    core.shutdown().await;
}

#[tokio::test]
async fn delayed_old_lift_cannot_restop_the_browser_after_a_newer_accepted_message() {
    let (core, page) = chat_with_a_tab("stops-browser-stale-repair", &[]).await;
    let shared = &core.shared;
    stop(shared, &["s"], "t1");
    let older = accepted(shared, "t2", super::generation(shared, "s"));
    stop(shared, &["s"], "t2");
    let newer = accepted(shared, "t3", super::generation(shared, "s"));
    super::epoch::lift_browser_stops(shared, newer);
    super::epoch::lift_browser_stops(shared, older);
    assert!(!stopped(&core, "s") && !stopped(&core, &page));
    assert_eq!(super::denied_for_test(shared, "s"), ["t1", "t2"]);
    core.shutdown().await;
}

#[tokio::test]
async fn child_stop_in_the_gap_keeps_only_that_child_stopped() {
    let (core, page) = chat_with_a_tab("stops-browser-child-gap", &["c"]).await;
    let shared = &core.shared;
    stop(shared, &["s", "c"], "t1");
    let lifted = accepted(shared, "t2", super::generation(shared, "s"));
    assert_eq!(lifted.len(), 2);
    super::stopped(shared, "c");
    super::epoch::lift_browser_stops(shared, lifted);
    assert!(!stopped(&core, "s") && !stopped(&core, &page));
    assert!(stopped(&core, "c"));
    core.shutdown().await;
}

#[tokio::test]
async fn a_child_stopped_on_its_own_before_the_reply_is_not_lifted() {
    let (core, page) = chat_with_a_tab("stops-browser-child-own", &["c"]).await;
    let shared = &core.shared;
    stop(shared, &["s", "c"], "t1");
    let at_send = super::generation(shared, "s");
    stop(shared, &["c"], "c1");
    let lifted = accepted(shared, "t2", at_send);
    assert_eq!(lifted.len(), 1);
    super::epoch::lift_browser_stops(shared, lifted);
    assert!(!stopped(&core, "s") && !stopped(&core, &page));
    assert!(stopped(&core, "c"));
    core.shutdown().await;
}

#[tokio::test]
async fn another_chat_and_a_never_stopped_chat_keep_their_browser_state() {
    let (core, page) = chat_with_a_tab("stops-browser-isolation", &[]).await;
    let shared = &core.shared;
    crate::browser::stop_for_chat(shared, "other");
    // No app Stop of s: an accepted send cannot touch browser sessions at all.
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"ordinary"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    assert!(stopped(&core, "other"));
    assert!(!stopped(&core, "s") && !stopped(&core, &page));
    stop(shared, &["s"], "t2");
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t3"}}),
    );
    assert!(stopped(&core, "other"));
    core.shutdown().await;
}

#[tokio::test]
async fn resolving_c1_under_a_second_stop_denies_c2_and_lifts_the_child_browser() {
    let (core, _) = chat_with_a_tab("stops-browser-resolve-second-stop", &[]).await;
    let shared = &core.shared;
    let server = ProcessRef {
        pid: 4242,
        start: StartToken(777),
    };
    super::script_processes(shared, Some(server), |_: ProcessRef| ProcessState::Running);
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t1","status":"in_progress"}),
        },
    );
    stop(shared, &["s"], "t1");
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"t2"}}),
    );
    let _ = shared.store.load(
        json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t1"}},
        "history":[],"turns":[{"id":"t1","status":"interrupted"}],"childSessions":[{"id":"c"}]}),
        vw_session::LoadKind::New,
    );
    super::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c","status":{"type":"running"}}),
        },
    );
    let child_page = shared
        .preview
        .as_ref()
        .unwrap()
        .service
        .create_web_tab("c")
        .unwrap();
    let _ = shared.store.load(json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t2"}},
        "history":[],"turns":[{"id":"t1","status":"interrupted"},{"id":"t2","status":"in_progress"}],
        "childSessions":[{"id":"c"}]}), vw_session::LoadKind::New);
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t2","status":"in_progress"}),
        },
    );
    stop(shared, &["s", "c"], "t2");
    crate::browser::stop_for_chat(shared, "other");
    assert!(stopped(&core, "c") && stopped(&core, &child_page));
    let _ = shared.store.load(
        json!({"session":{"id":"s","status":{"type":"running","activeTurnId":"t2"}},
        "history":[],"turns":[{"id":"t1","status":"interrupted","startedAt":1,"completedAt":20},
            {"id":"t2","status":"interrupted","startedAt":25,"completedAt":40}],
        "childSessions":[{"id":"c"}]}),
        vw_session::LoadKind::New,
    );
    let _ = shared.store.load(
        json!({"session":{"id":"c","status":{"type":"running","activeTurnId":"c2"}},
        "history":[],"turns":[{"id":"c1","status":"interrupted","startedAt":10,"completedAt":20},
            {"id":"c2","status":"in_progress","startedAt":30}]}),
        vw_session::LoadKind::New,
    );
    super::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c","status":{"type":"running","activeTurnId":"c2"}}),
        },
    );
    assert_eq!(super::denied_for_test(shared, "c"), ["c1", "c2"]);
    super::sent(
        shared,
        None,
        super::generation(shared, "s"),
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"again"}]}),
        &json!({"turn":{"id":"t3"}}),
    );
    assert!(!stopped(&core, "c") && !stopped(&core, &child_page));
    assert!(stopped(&core, "other"));
    let hook = json!({"session_id":"c","parent_session_id":"s","tool_call_id":"call",
        "tool_name":"mcp_vw.browser_act","tool_input":{"action":"navigate"},
        "vw_hook_turn":{"turnId":"c2","pid":server.pid,"startToken":server.start.0}});
    assert_eq!(
        super::HookAdmission::admit(shared, "c", "s", &hook)
            .await
            .err()
            .as_deref(),
        Some(super::STOPPED_HOOK)
    );
    core.shutdown().await;
}
