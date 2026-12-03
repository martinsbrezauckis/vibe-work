//! The store effect of an accepted `turn/start` or `turn/retry` on a core without Vibe: the chat reads running from Vibe's reply on,
//! before Vibe's own events for the turn arrive (they can lag the reply by tens of seconds).
//! Also checks result projection and observation for bounded same-session resumes and authoritative replacements.
use serde_json::{Value, json};
use vw_session::LoadKind;

fn idle() -> Value {
    json!({"session":{"id":"s", "harness":"unified", "createdAt":1000, "bumpedAt":2000,
        "status":{"type":"idle"}}, "eventId":3, "turns":[{"id":"t1", "status":"completed"}], "history":[]})
}

/// The turn shape from Vibe 3.0.3's `turn/start` reply (golden capture), also used by 3.1.5 retry.
fn reply(turn: &str) -> Value {
    json!({"lastEventId":3, "turn":{"id":turn, "sessionId":"s", "status":"in_progress", "inputEntryId":null,
        "startedAt":5, "completedAt":null, "error":null, "stopReason":null, "queueItemId":null}})
}

/// What the window's composer reads to decide between a new turn and steer or queue
/// (`ui/src/features/composer/model/session.ts` `runningTurnId`).
fn running_turn(state: &Value) -> Option<String> {
    let status = &state["session"]["status"];
    if matches!(status["type"].as_str(), Some("running" | "blocked")) {
        return status["activeTurnId"].as_str().map(str::to_owned);
    }
    state["turns"]
        .as_array()?
        .iter()
        .rev()
        .find(|t| t["status"] == "in_progress")
        .and_then(|t| t["id"].as_str().map(str::to_owned))
}

#[tokio::test]
async fn an_accepted_start_or_retry_makes_the_chat_read_running_before_vibes_events() {
    let core = crate::offline_core::start("accepted-turn").await;
    let shared = &core.shared;
    let _ = shared.store.load(idle(), LoadKind::New).unwrap();
    for (method, turn, params) in [
        (
            "turn/start",
            "t2",
            json!({"sessionId":"s", "input":[{"type":"text","text":"hi"}]}),
        ),
        (
            "turn/retry",
            "t3",
            json!({"sessionId":"s", "expectedTurnId":"t2", "idempotencyKey":"click"}),
        ),
    ] {
        super::observe(shared, method, &params, &reply(turn))
            .await
            .unwrap();
        let state = super::snapshot(shared, "s").unwrap().state;
        assert_eq!(
            running_turn(&state).as_deref(),
            Some(turn),
            "the window must see the chat running {turn}: {state}"
        );
        assert!(
            state["turns"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == turn && t["status"] == "in_progress"),
            "{state}"
        );
        // Vibe ends the turn; the next accepted start is listed again.
        let mut done = reply(turn)["turn"].clone();
        done["status"] = json!(if method == "turn/start" {
            "failed"
        } else {
            "completed"
        });
        let view = shared.store.view("s").unwrap();
        let next = view.last_event_id + 1;
        let _ = shared.store.apply(vw_session::Notification::new(
            "turn/completed",
            json!({"sessionId":"s", "eventId":next, "turn":done}),
        ));
        let _ = shared.store.apply(vw_session::Notification::new(
            "session/updated",
            json!({"sessionId":"s", "eventId":next + 1, "patch":[
                {"op":"remove","path":"/status/activeTurnId"},
                {"op":"replace","path":"/status/type","value":"idle"}]}),
        ));
        let state = super::snapshot(shared, "s").unwrap().state;
        assert_eq!(running_turn(&state), None, "{state}");
    }
}

#[tokio::test]
async fn tagged_resume_observation_uses_its_pre_request_fence() {
    let core = crate::offline_core::start("resume-fence-observation").await;
    let shared = &core.shared;
    let mut original = idle();
    original["eventId"] = json!(3);
    let _ = shared
        .store
        .load_from(1, original.clone(), LoadKind::New)
        .unwrap()
        .unwrap();
    for id in 4..=9 {
        let _ = shared.store.apply_from(1, vw_session::Notification::new("session/updated", json!({"sessionId":"s", "eventId":id, "patch":[{"op":"add", "path":"/updatedAt", "value":id}]})));
    }
    let fence = shared.store.resume_fence("s");
    original["eventId"] = json!(5);
    super::observe_fenced_from(
        shared,
        "session/resume",
        &json!({"sessionId":"s"}),
        &json!({"state":original}),
        Some(1),
        fence.as_ref(),
    )
    .await
    .unwrap();
    assert_eq!(shared.store.view("s").unwrap().last_event_id, 5);
    let _ = shared.store.apply_from(1, vw_session::Notification::new("session/updated", json!({"sessionId":"s", "eventId":6, "patch":[{"op":"add", "path":"/updatedAt", "value":42}]})));
    assert_eq!(
        shared.store.view("s").unwrap().state["session"]["updatedAt"],
        42
    );
    core.shutdown().await;
}

/// `session/turn/enqueue` answers only a queue item id: nothing is listed (Vibe's queue events say what runs).
#[tokio::test]
async fn an_enqueue_reply_lists_no_turn() {
    let core = crate::offline_core::start("accepted-enqueue").await;
    let shared = &core.shared;
    let _ = shared.store.load(idle(), LoadKind::New).unwrap();
    super::observe(
        shared,
        "session/turn/enqueue",
        &json!({"sessionId":"s", "entries":[]}),
        &json!({"queueItemId":"q1"}),
    )
    .await
    .unwrap();
    let state = super::snapshot(shared, "s").unwrap().state;
    assert_eq!(running_turn(&state), None);
    assert_eq!(state["turns"].as_array().unwrap().len(), 1);
}

fn history_state(id: &str) -> Value {
    let mut state = idle();
    state["session"]["id"] = json!(id);
    state["history"] = json!([
        {"id":"early", "type":"message", "role":"user", "content":[]},
        {"id":"recent", "type":"message", "role":"assistant", "content":[]}
    ]);
    state["historyBeforeCursor"] = json!("before-loaded");
    state
}

#[tokio::test]
async fn resume_and_continue_results_keep_the_same_history_as_the_store() {
    let core = crate::offline_core::start("resume-prefix").await;
    let shared = &core.shared;
    for method in ["session/resume", "session/continue"] {
        let full = history_state("s");
        let _ = shared.store.load(full.clone(), LoadKind::New).unwrap();
        let mut page = full.clone();
        page["history"] = json!([full["history"][1]]);
        page["historyBeforeCursor"] = json!("before-tail");
        // Continue chooses the latest eligible session; its protocol params carry no session ID.
        let params = if method == "session/continue" {
            json!({})
        } else {
            json!({"sessionId":"s"})
        };
        let mut result = json!({"state":page});
        // The dispatcher projects before observing, then returns this result to generic callers.
        super::project_result(shared, method, &params, &mut result);
        super::observe(shared, method, &params, &result)
            .await
            .unwrap();
        let snapshot = super::snapshot(shared, "s").unwrap();
        assert_eq!(result["state"]["history"], full["history"], "{method}");
        assert_eq!(result["state"]["history"], snapshot.state["history"]);
        assert_eq!(result["state"]["historyBeforeCursor"], "before-loaded");
        assert_eq!(snapshot.state["historyBeforeCursor"], "before-loaded");
    }
}

#[tokio::test]
async fn replacement_and_import_results_never_inherit_history() {
    let core = crate::offline_core::start("resume-authoritative").await;
    let shared = &core.shared;
    for method in [
        "session/history/clear",
        "session/rewind",
        "session/compact",
        "session/start",
        "session/fork",
        "session/resume",
    ] {
        let full = history_state("s");
        let _ = shared.store.load(full.clone(), LoadKind::New).unwrap();
        let mut page = full.clone();
        page["history"] = json!([full["history"][1]]);
        page["historyBeforeCursor"] = json!("before-tail");
        let params = if method == "session/resume" {
            // Even if the destination was previewed, a returned different id is an authoritative new load.
            let _ = shared
                .store
                .load(history_state("source"), LoadKind::New)
                .unwrap();
            json!({"sessionId":"source"})
        } else {
            json!({"sessionId":"s", "sourceSessionId":"s"})
        };
        let mut result = json!({"state":page.clone()});
        super::project_result(shared, method, &params, &mut result);
        super::observe(shared, method, &params, &result)
            .await
            .unwrap();
        assert_eq!(result["state"]["history"], page["history"], "{method}");
        assert_eq!(
            super::snapshot(shared, "s").unwrap().state["history"],
            page["history"],
            "{method}"
        );
        if method == "session/resume" {
            assert_eq!(
                super::snapshot(shared, "source").unwrap().state["history"],
                full["history"]
            );
        }
    }
}
