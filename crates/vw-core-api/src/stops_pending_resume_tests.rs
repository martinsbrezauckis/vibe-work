//! Stale Stop cancels only a held resume for its own chat, keeping stale-turn and live-work protections.
//! Uses the dispatcher, a fake stdio Vibe and the real proxy's pending-hold bookkeeping; no model is called.

use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use vw_supervisor::{ModelRequests, SecretProvider};

use crate::{Command, ErrorCode, Origin, channels::test_server::Rig};

async fn rig(name: &str) -> (Rig, Arc<dyn ModelRequests>) {
    let provider =
        vw_keyproxy::ProxySecretProvider::new(Arc::new(vw_keyproxy::TokenSlot::default()));
    let requests = provider
        .model_requests()
        .unwrap_or_else(|| panic!("proxy model controller"));
    (Rig::with_secrets(name, Arc::new(provider)).await, requests)
}

fn load(rig: &Rig, chat: &str, live: Option<&str>) {
    let state = json!({
        "session":{"id":chat,"cwd":"/w","status":live.map_or_else(
            || json!({"type":"idle"}),
            |turn| json!({"type":"running","activeTurnId":turn}))},
        "turns":[{"id":"old","status":"interrupted"}], "history":[]
    });
    let mut state = state;
    if let Some(turn) = live {
        state["turns"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("turns"))
            .push(json!({"id":turn,"status":"in_progress"}));
    }
    let _ = rig
        .core
        .shared
        .store
        .load(state, vw_session::LoadKind::New)
        .unwrap_or_else(|error| panic!("chat state: {error}"));
}

fn command(raw: bool, chat: &str) -> Command {
    if raw {
        Command::Call {
            method: "turn/interrupt".into(),
            params: json!({"sessionId":chat,"expectedTurnId":"old"}),
            confirmation_token: None,
        }
    } else {
        Command::InterruptTurn {
            session_id: chat.into(),
            expected_turn_id: "old".into(),
        }
    }
}

async fn stale(rig: &Rig, raw: bool, chat: &str) {
    let before = rig
        .core
        .shared
        .store
        .view(chat)
        .unwrap_or_else(|| panic!("loaded chat"))
        .state;
    let generation = super::generation(&rig.core.shared, chat);
    let Err(error) = rig.core.execute(Origin::DebugApi, command(raw, chat)).await else {
        panic!("stale Stop was accepted");
    };
    assert_eq!(error.code, ErrorCode::ServerError);
    assert_eq!(error.server_code.as_deref(), Some("conflict"));
    assert_eq!(error.method.as_deref(), Some("turn/interrupt"));
    assert_eq!(super::generation(&rig.core.shared, chat), generation);
    assert_eq!(
        rig.core
            .shared
            .store
            .view(chat)
            .unwrap_or_else(|| panic!("chat kept"))
            .state,
        before
    );
    assert!(!super::personally_stopped(&rig.core.shared, chat));
    assert_eq!(rig.sent("turn/interrupt"), 0);
    assert_eq!(rig.sent("session/resume"), 0);
}

fn hold(requests: &dyn ModelRequests, chat: &str) -> Box<dyn vw_supervisor::ModelRequestHold> {
    requests
        .hold(chat, "old", &[], Duration::from_secs(30))
        .unwrap_or_else(|error| panic!("resume hold: {error}"))
}

fn approval(rig: &Rig, chat: &str) -> String {
    rig.core
        .shared
        .asks
        .open_own(
            "approval",
            Some(chat.into()),
            vw_ask::Requester::Agent,
            vec![vw_ask::Choice::Once, vw_ask::Choice::No],
            None,
        )
        .ask
        .id
        .clone()
}

#[tokio::test]
async fn a_stale_stop_cancels_its_held_send_twice_and_allows_a_later_send() {
    for raw in [false, true] {
        let (rig, requests) = rig(&format!("stop-held-{raw}")).await;
        load(&rig, "chat", None);
        let mut pending = hold(requests.as_ref(), "chat");
        stale(&rig, raw, "chat").await;
        stale(&rig, raw, "chat").await;
        assert!(pending.release().is_err(), "Stop must cancel the held Send");
        drop(pending);
        let mut later = hold(requests.as_ref(), "chat");
        assert!(later.release().is_ok(), "a later Send remains possible");
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_stale_stop_without_a_waiting_send_keeps_its_conflict_and_approval() {
    for raw in [false, true] {
        let (rig, requests) = rig(&format!("stop-no-held-{raw}")).await;
        load(&rig, "chat", None);
        let ask = approval(&rig, "chat");
        stale(&rig, raw, "chat").await;
        assert!(rig.core.shared.asks.get(&ask).is_some());
        assert!(hold(requests.as_ref(), "chat").release().is_ok());
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_stale_stop_keeps_a_newer_live_turn_and_approval_even_with_a_hold() {
    for raw in [false, true] {
        let (rig, requests) = rig(&format!("stop-held-newer-{raw}")).await;
        load(&rig, "chat", Some("newer"));
        let ask = approval(&rig, "chat");
        let mut pending = hold(requests.as_ref(), "chat");
        stale(&rig, raw, "chat").await;
        assert!(
            pending.release().is_ok(),
            "a newer live turn must remain untouched"
        );
        assert!(rig.core.shared.asks.get(&ask).is_some());
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_stale_stop_keeps_another_chats_waiting_send() {
    for raw in [false, true] {
        let (rig, requests) = rig(&format!("stop-held-other-{raw}")).await;
        load(&rig, "chat", None);
        load(&rig, "other", Some("other-live"));
        let before: Value = rig
            .core
            .shared
            .store
            .view("other")
            .unwrap_or_else(|| panic!("other chat"))
            .state;
        let mut pending = hold(requests.as_ref(), "other");
        stale(&rig, raw, "chat").await;
        assert!(
            pending.release().is_ok(),
            "another chat's Send must remain held normally"
        );
        assert_eq!(
            rig.core
                .shared
                .store
                .view("other")
                .unwrap_or_else(|| panic!("other chat kept"))
                .state,
            before
        );
        rig.finish().await;
    }
}
