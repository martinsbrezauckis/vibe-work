//! A steer that does not belong to the chat's running turn in this server generation is refused before the core
//! reopens the chat, interrupts its old turn or sends anything, for the typed command and for the raw call, and is
//! checked again right before the send. Steering the live turn works as before.
//! Uses the fake Vibe of the registry's tests, the supervisor, the registry, the store and the gate.

use serde_json::{Value, json};
use vw_session::LoadKind;

use crate::channels::test_server::Rig;
use crate::{Command, CoreError, ErrorCode, Origin};

fn state(chat: &str, turn: &str, running: bool) -> Value {
    let (status, turn_status) = if running {
        (
            json!({"type": "running", "activeTurnId": turn}),
            "in_progress",
        )
    } else {
        (json!({"type": "idle"}), "completed")
    };
    json!({
        "session": {"id": chat, "harness": "unified", "cwd": "/w", "status": status},
        "turns": [{"id": turn, "status": turn_status}],
        "history": [],
    })
}

fn load(rig: &Rig, state: Value, kind: LoadKind) {
    let _ = rig
        .core
        .shared
        .store
        .load(state, kind)
        .unwrap_or_else(|error| panic!("loading the chat failed: {error}"));
}

fn typed(chat: &str, turn: &str) -> Command {
    Command::SteerTurn {
        session_id: chat.to_owned(),
        expected_turn_id: turn.to_owned(),
        message: vec![json!({"type": "text", "text": "and also this"})],
        client_user_message_id: None,
    }
}

fn raw(chat: &str, turn: &str) -> Command {
    serde_json::from_value(json!({
        "type": "call", "method": "turn/steer",
        "params": {
            "sessionId": chat, "expectedTurnId": turn,
            "message": [{"type": "text", "text": "and also this"}],
        },
    }))
    .unwrap_or_else(|error| panic!("building the raw command failed: {error}"))
}

fn assert_stale(error: &CoreError) {
    assert_eq!(error.code, ErrorCode::ServerError, "{error:?}");
    assert_eq!(
        error.server_code.as_deref(),
        Some("stale_turn"),
        "{error:?}"
    );
}

/// Nothing reached Vibe for the chat: no resume, no interrupt, no steer, no channel.
fn assert_untouched(rig: &Rig, chat: &str) {
    for method in ["session/resume", "turn/interrupt", "turn/steer"] {
        assert_eq!(rig.sent(method), 0, "{method} was sent");
    }
    let channels = &rig.core.shared.channels;
    assert!(!channels.has_channel(chat));
    assert!(!channels.is_restoring(chat));
    assert_eq!(channels.open_channels().len(), 0);
}

#[tokio::test]
async fn a_steer_for_a_turn_of_an_earlier_server_opens_interrupts_and_sends_nothing() {
    for (how, command) in [("typed", typed("chat", "old")), ("raw", raw("chat", "old"))] {
        let rig = Rig::new(&format!("steer-old-{how}")).await;
        // After a server change the chat still shows the turn it ran, and no channel of this server carries it.
        load(&rig, state("chat", "old", true), LoadKind::New);
        let before = rig.core.shared.store.view("chat").unwrap().state;
        let reads = rig.sent("session/read");
        let error = rig
            .core
            .execute(Origin::DebugApi, command)
            .await
            .expect_err("the steer was forwarded for a turn of an earlier server");
        assert_stale(&error);
        assert_untouched(&rig, "chat");
        assert_eq!(rig.sent("session/read"), reads);
        assert_eq!(rig.core.shared.store.view("chat").unwrap().state, before);
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_steer_for_a_chat_the_core_does_not_know_is_refused_without_opening_it() {
    let rig = Rig::new("steer-unknown").await;
    let error = rig
        .core
        .execute(Origin::DebugApi, typed("unknown", "t"))
        .await
        .expect_err("the steer was forwarded for a chat nobody has loaded");
    assert_stale(&error);
    assert_untouched(&rig, "unknown");
    rig.finish().await;
}

#[tokio::test]
async fn a_steer_for_the_live_turn_works_also_right_after_a_reopen_of_this_server() {
    let rig = Rig::new("steer-live").await;
    // A normal reopen by the person's own send, in this server generation.
    rig.core
        .forward(
            Origin::Ui,
            "turn/start",
            json!({"sessionId": "chat", "message": [{"type": "text", "text": "Continue"}]}),
            None,
        )
        .await
        .unwrap();
    assert!(rig.core.shared.channels.has_channel("chat"));
    load(&rig, state("chat", "t1", true), LoadKind::Replace);
    for (steered, command) in [(1, typed("chat", "t1")), (2, raw("chat", "t1"))] {
        rig.core
            .execute(Origin::DebugApi, command)
            .await
            .unwrap_or_else(|error| panic!("the live turn was refused: {error:?}"));
        assert_eq!(rig.sent("turn/steer"), steered);
    }
    // The same id names another chat's turn: that chat's own turn decides, not the id.
    load(&rig, state("other", "t1", true), LoadKind::New);
    let error = rig
        .core
        .execute(Origin::DebugApi, typed("other", "t1"))
        .await
        .expect_err("a chat without a channel was steered");
    assert_stale(&error);
    assert_eq!(rig.sent("turn/steer"), 2);
    assert_eq!(rig.sent("session/resume"), 1, "the other chat was reopened");
    rig.finish().await;
}

#[tokio::test]
async fn a_forwarded_steer_whose_turn_ends_while_it_waits_is_refused_before_the_send() {
    let rig = Rig::new("steer-ends").await;
    rig.core
        .forward(
            Origin::Ui,
            "turn/start",
            json!({"sessionId": "chat", "message": [{"type": "text", "text": "Continue"}]}),
            None,
        )
        .await
        .unwrap();
    load(&rig, state("chat", "t1", true), LoadKind::Replace);
    // The forward has no check of its own at the top: the only check that can refuse it is the one before the send.
    // The chat's lock stands for every wait before that send; the turn ends while the steer holds there.
    let held = rig.core.shared.plugin_refresh.lock("chat").await;
    let core = rig.core.clone();
    let steer = tokio::spawn(async move {
        core.forward(
            Origin::DebugApi,
            "turn/steer",
            json!({
                "sessionId": "chat", "expectedTurnId": "t1",
                "message": [{"type": "text", "text": "and also this"}],
            }),
            None,
        )
        .await
    });
    load(&rig, state("chat", "t1", false), LoadKind::Replace);
    drop(held);
    let error = steer
        .await
        .unwrap()
        .expect_err("the steer was sent after its turn ended");
    assert_stale(&error);
    assert_eq!(rig.sent("turn/steer"), 0);
    rig.finish().await;
}

#[tokio::test]
async fn a_typed_steer_is_checked_again_after_the_running_turn_ends() {
    let rig = Rig::new("steer-final-barrier").await;
    let id = "barrier-chat";
    rig.core
        .forward(
            Origin::Ui,
            "turn/start",
            json!({"sessionId": id, "message": [{"type": "text", "text": "Continue"}]}),
            None,
        )
        .await
        .unwrap();
    load(&rig, state(id, "t1", true), LoadKind::Replace);
    let (reached, resume) =
        crate::dispatch_compaction::test_hook::pause("steer-final:barrier-chat");
    let core = rig.core.clone();
    let steer = tokio::spawn(async move { core.execute(Origin::Ui, typed(id, "t1")).await });
    tokio::time::timeout(std::time::Duration::from_secs(20), reached)
        .await
        .expect("the steer never reached the final check")
        .expect("the steer stopped before the final check");
    load(&rig, state(id, "t1", false), LoadKind::Replace);
    resume.send(()).expect("the steer stopped while paused");
    let error = steer
        .await
        .unwrap()
        .expect_err("a completed turn was steered");
    assert_stale(&error);
    assert_eq!(rig.sent("turn/steer"), 0);
    rig.finish().await;
}

#[tokio::test]
async fn a_steer_whose_chat_loses_its_channel_while_it_waits_does_not_reopen_the_chat() {
    let rig = Rig::new("steer-lost").await;
    rig.core
        .forward(
            Origin::Ui,
            "turn/start",
            json!({"sessionId": "chat", "message": [{"type": "text", "text": "Continue"}]}),
            None,
        )
        .await
        .unwrap();
    load(&rig, state("chat", "t1", true), LoadKind::Replace);
    let resumes = rig.sent("session/resume");
    let channels = rig.core.shared.channels.clone();
    // The steer passed its first check and waits for the chat's lock; the chat's channel goes (a server change drops
    // every channel of the old generation) while the store still shows the turn running.
    let held = rig.core.shared.plugin_refresh.lock("chat").await;
    let core = rig.core.clone();
    let steer = tokio::spawn(async move {
        core.forward(
            Origin::DebugApi,
            "turn/steer",
            json!({
                "sessionId": "chat", "expectedTurnId": "t1",
                "message": [{"type": "text", "text": "and also this"}],
            }),
            None,
        )
        .await
    });
    assert!(channels.close("chat").await);
    drop(held);
    let error = steer
        .await
        .unwrap()
        .expect_err("the steer reopened the chat");
    assert_stale(&error);
    assert_eq!(rig.sent("session/resume"), resumes, "the chat was reopened");
    assert_eq!(rig.sent("turn/steer"), 0);
    assert!(!channels.has_channel("chat"));
    rig.finish().await;
}

/// The cancellation helper must remain safe if a future caller passes an ordinary RPC.
#[tokio::test]
async fn other_calls_cannot_cancel_a_waiting_send() {
    use std::{sync::Arc, time::Duration};
    use vw_supervisor::SecretProvider;

    let provider =
        vw_keyproxy::ProxySecretProvider::new(Arc::new(vw_keyproxy::TokenSlot::default()));
    let requests = provider
        .model_requests()
        .unwrap_or_else(|| panic!("proxy model controller"));
    let rig = Rig::with_secrets("held-send-method-scope", Arc::new(provider)).await;
    for method in ["turn/steer", "session/read"] {
        let mut hold = requests
            .hold("chat", "old", &[], Duration::from_secs(30))
            .unwrap_or_else(|error| panic!("resume hold: {error}"));
        super::cancel_held_send(
            &rig.core.shared,
            &Command::Call {
                method: method.into(),
                params: json!({"sessionId":"chat","expectedTurnId":"old"}),
                confirmation_token: None,
            },
        );
        assert!(
            hold.release().is_ok(),
            "a non-Stop call cancelled a waiting Send"
        );
    }
    rig.finish().await;
}
