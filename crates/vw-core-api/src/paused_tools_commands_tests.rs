//! The person's next message resumes a paused browser on every route the window and the Debug API send a message by:
//! the typed `StartTurn`/`SteerTurn` and the generic `Call` the composer uses (`turn/start`, `turn/steer`, a queued
//! message and a queued message sent now). A call that is not a message (an edit of a queued message, an interrupt, a
//! read) and a message to another chat leave the pause alone; the agent's own tool calls never reach this route.
//!
//! PREDICT (written before the generic route counted): the composer's `Call {method:"turn/steer"}` and
//! `Call {method:"turn/start"}` leave the browser paused (only the typed commands were matched), so every
//! `Call` case below fails on `is_paused == false`; the typed and the "not a message" cases already pass.
use crate::paused_tools::BROWSER;
use crate::{Command, Origin};
use serde_json::{Value, json};
use std::sync::Arc;
use vw_preview::{
    ConsoleEntry, EngineFuture, HistoryStep, MountId, MountSpec, Placement, PreviewEngine,
    PreviewHooks, Storage,
};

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

#[tokio::test]
async fn pause_cancels_an_existing_focus_wait_in_only_its_chat() {
    let core = crate::offline_core::start_with("pause-cancels-focus-wait", |config, root| {
        config.preview = Some(crate::PreviewSetup {
            engine: Arc::new(EmptyBrowserEngine),
            config: vw_preview::PreviewConfig::new(root.join("preview")),
            guard: None,
        });
    })
    .await;
    for chat in ["a", "b"] {
        let _ = core
            .shared
            .store
            .load(
                json!({
                    "session":{"id":chat,"status":{"type":"running","activeTurnId":"t"}},
                    "history":[],"turns":[{"id":"t","status":"in_progress"}]
                }),
                vw_session::LoadKind::New,
            )
            .unwrap();
    }
    let hub = core.shared.preview.as_ref().unwrap();
    let page_a = hub.service.create_web_tab("a").unwrap();
    let page_b = hub.service.create_web_tab("b").unwrap();
    let mut a = hub.browser.sessions().cancel_signal(&page_a);
    let mut b = hub.browser.sessions().cancel_signal(&page_b);
    a.borrow_and_update();
    b.borrow_and_update();
    crate::paused_tools_commands::run(
        &core.shared,
        crate::PausedToolsRequest::Pause {
            session_id: "a".into(),
            place: None,
        },
    )
    .unwrap();
    assert!(
        a.has_changed().unwrap(),
        "queued act in paused chat must cancel"
    );
    assert!(
        !b.has_changed().unwrap(),
        "another chat must remain authorized"
    );
    core.shutdown().await;
}

async fn paused_core(name: &str) -> crate::Core {
    let core = crate::offline_core::start_with(name, |_, _| {}).await;
    for id in ["a", "b"] {
        let _ = core
            .shared
            .store
            .load(
                json!({
                    "session":{"id":id,"status":{"type":"running","activeTurnId":"t"}},
                    "history":[],"turns":[{"id":"t","status":"in_progress"}]
                }),
                vw_session::LoadKind::New,
            )
            .unwrap();
    }
    core.shared.paused_tools.pause("a", BROWSER, "Chrome");
    core
}

fn call(method: &str, params: Value) -> Command {
    Command::Call {
        method: method.into(),
        params,
        confirmation_token: None,
    }
}

/// The composer's own params shapes (`ui/src/state/composerSend.ts`).
fn person_messages() -> Vec<(&'static str, Command)> {
    let text = json!([{"type":"text","text":"use the other link"}]);
    vec![
        (
            "typed StartTurn",
            Command::StartTurn {
                session_id: "a".into(),
                message: vec![],
                client_user_message_id: None,
            },
        ),
        (
            "typed SteerTurn",
            Command::SteerTurn {
                session_id: "a".into(),
                expected_turn_id: "t".into(),
                message: vec![],
                client_user_message_id: None,
            },
        ),
        (
            "composer steer",
            call(
                "turn/steer",
                json!({"sessionId":"a","message":text,"clientUserMessageId":"u1","expectedTurnId":"t"}),
            ),
        ),
        (
            "composer send",
            call(
                "turn/start",
                json!({"sessionId":"a","message":text,"clientUserMessageId":"u2"}),
            ),
        ),
        (
            "composer queue",
            call(
                "session/turn/enqueue",
                json!({"sessionId":"a","entries":[{"role":"user","content":text}]}),
            ),
        ),
        (
            "queued message sent now",
            call(
                "session/turn/queue/steer",
                json!({"sessionId":"a","queueItemId":"q1"}),
            ),
        ),
    ]
}

#[tokio::test]
async fn every_person_message_route_resumes_the_paused_browser() {
    for origin in [Origin::Ui, Origin::DebugApi] {
        for (label, command) in person_messages() {
            let core = paused_core("pause-message-routes").await;
            // A steer without a live channel is stale and must not unpause the browser.
            let stale_steer = matches!(label, "typed SteerTurn" | "composer steer");
            let result = core.execute(origin, command).await;
            if stale_steer {
                let error = result.expect_err("a detached steer must be refused");
                assert_eq!(error.server_code.as_deref(), Some("stale_turn"));
                assert!(core.shared.paused_tools.is_paused("a", BROWSER));
                assert!(!core.shared.channels.has_channel("a"));
            } else {
                assert!(
                    !core.shared.paused_tools.is_paused("a", BROWSER),
                    "{label} from {origin:?} resumes"
                );
            }
            core.shutdown().await;
        }
    }
}

#[tokio::test]
async fn a_live_steer_resumes_the_paused_browser() {
    for origin in [Origin::Ui, Origin::DebugApi] {
        for (label, command) in person_messages()
            .into_iter()
            .filter(|(label, _)| matches!(*label, "typed SteerTurn" | "composer steer"))
        {
            let core = paused_core("pause-live-steer").await;
            let mut running = core.shared.store.view("a").unwrap().state;
            running["session"]["cwd"] = json!(core.shared.default_cwd);
            let calls = Arc::default();
            let peer = crate::refresh_notice_tests::attach_mock_channel(
                &core,
                "a",
                41,
                Arc::clone(&calls),
            );
            // The mock helper loads an idle session; restore the live turn before issuing a steer.
            let _ = core
                .shared
                .store
                .load(running, vw_session::LoadKind::Replace)
                .unwrap();
            core.execute(origin, command)
                .await
                .unwrap_or_else(|error| panic!("{label} was refused: {error:?}"));
            assert!(!core.shared.paused_tools.is_paused("a", BROWSER));
            assert!(
                calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(_, method)| method == "turn/steer")
            );
            drop(peer);
            core.shutdown().await;
        }
    }
}

#[tokio::test]
async fn window_and_direct_debug_retry_resume_paused_work() {
    let params = json!({"sessionId":"a", "expectedTurnId":"t", "idempotencyKey":"click"});
    let core = paused_core("pause-window-retry").await;
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"a","status":{"type":"idle"}},
                   "history":[],"turns":[{"id":"t","status":"failed"}]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    assert!(core.shared.paused_tools.is_paused("a", BROWSER));
    let _ = core
        .execute(Origin::Ui, call("turn/retry", params.clone()))
        .await;
    assert!(!core.shared.paused_tools.is_paused("a", BROWSER));
    core.shutdown().await;

    let core = paused_core("pause-debug-retry").await;
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"a","status":{"type":"idle"}},
                   "history":[],"turns":[{"id":"t","status":"failed"}]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    assert!(core.shared.paused_tools.is_paused("a", BROWSER));
    let _ = core
        .execute(Origin::DebugApi, call("turn/retry", params))
        .await;
    assert!(!core.shared.paused_tools.is_paused("a", BROWSER));
    core.shutdown().await;

    for (label, params) in [
        ("missing chat", json!({})),
        ("non-object params", json!("a")),
        (
            "another chat",
            json!({"sessionId":"b", "expectedTurnId":"t", "idempotencyKey":"other"}),
        ),
    ] {
        let core = paused_core("pause-debug-retry-other-chat").await;
        let _ = core
            .execute(Origin::DebugApi, call("turn/retry", params))
            .await;
        assert!(
            core.shared.paused_tools.is_paused("a", BROWSER),
            "{label} must not resume the first chat"
        );
        core.shutdown().await;
    }
}

#[tokio::test]
async fn calls_that_are_not_a_message_to_this_chat_keep_the_pause() {
    for (label, command) in [
        (
            "edit of a queued message",
            call(
                "session/turn/queue/replace",
                json!({"sessionId":"a","queueItemId":"q1","entries":[]}),
            ),
        ),
        (
            "removal of a queued message",
            call(
                "session/turn/queue/remove",
                json!({"sessionId":"a","queueItemId":"q1"}),
            ),
        ),
        ("read", call("session/read", json!({"sessionId":"a"}))),
        (
            "message to another chat",
            call(
                "turn/steer",
                json!({"sessionId":"b","message":[],"expectedTurnId":"t"}),
            ),
        ),
        ("message without a chat", call("turn/start", json!({}))),
        ("params not an object", call("turn/start", json!("a"))),
        (
            "typed message to another chat",
            Command::StartTurn {
                session_id: "b".into(),
                message: vec![],
                client_user_message_id: None,
            },
        ),
    ] {
        let core = paused_core("pause-not-a-message").await;
        let _ = core.execute(Origin::Ui, command).await;
        assert!(
            core.shared.paused_tools.is_paused("a", BROWSER),
            "{label} keeps the pause"
        );
        core.shutdown().await;
    }
}
