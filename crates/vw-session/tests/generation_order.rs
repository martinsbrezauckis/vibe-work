//! A late accepted reply must not revive work from a replaced process.

use serde_json::json;
use vw_session::{Change, Delivery, LoadKind, Notification, SessionStore};

#[test]
fn delayed_old_accepted_reply_does_not_revive_the_old_turn() {
    let store = SessionStore::new();
    let _ = store
        .load(
            json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    // The live generation-2 reply reaches the store before the delayed generation-1 reply.
    let _ = store.note_accepted_turn_from(2, "s", &json!({"id":"t2", "status":"in_progress"}));
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t1", "status":"in_progress"}));
    let state = store.view("s").unwrap().state;
    assert_eq!(state["session"]["status"]["activeTurnId"], "t2");
    assert_eq!(
        store.view("s").unwrap().turn_generations.get("t2"),
        Some(&2)
    );
    assert!(
        !state["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|turn| { turn["id"] == "t1" && turn["status"] == "in_progress" }),
        "late old reply revived t1: {state}"
    );
}

#[test]
fn an_accepted_turn_already_in_the_snapshot_publishes_its_origin() {
    let store = SessionStore::new();
    let _ = store.load(json!({"session":{"id":"s", "status":{"type":"running", "activeTurnId":"t1"}}, "turns":[{"id":"t1", "status":"in_progress"}], "history":[], "eventId":1}), LoadKind::New).unwrap();
    let sub = store.subscribe(64);
    let _ = sub.drain();
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t1", "status":"in_progress"}));
    let events = sub.drain();
    assert!(events.iter().any(|event| matches!(event, Delivery::TaggedChange(Change::TurnUpserted { turn, .. }, 1) if turn["id"] == "t1")), "{events:?}");
}

#[test]
fn a_duplicate_start_already_in_the_snapshot_publishes_its_origin() {
    let store = SessionStore::new();
    let _ = store.load(json!({"session":{"id":"s", "status":{"type":"running", "activeTurnId":"t1"}}, "turns":[{"id":"t1", "status":"in_progress"}], "history":[], "eventId":1}), LoadKind::New).unwrap();
    let sub = store.subscribe(64);
    let _ = sub.drain();
    let _ = store.apply_from(
        1,
        Notification::new(
            "turn/started",
            json!({"sessionId":"s", "eventId":1, "turn":{"id":"t1", "status":"in_progress"}}),
        ),
    );
    let events = sub.drain();
    assert!(events.iter().any(|event| matches!(event, Delivery::TaggedChange(Change::TurnUpserted { turn, .. }, 1) if turn["id"] == "t1")), "{events:?}");
}

#[test]
fn a_late_old_reply_does_not_change_an_existing_unproven_turn() {
    let store = SessionStore::new();
    let _ = store.load(json!({"session":{"id":"s", "status":{"type":"running", "activeTurnId":"t1"}}, "turns":[{"id":"t1", "status":"in_progress"}], "history":[]}), LoadKind::New).unwrap();
    assert!(store.advance_generation(1).is_some());
    assert!(store.advance_generation(2).is_some());
    assert_eq!(
        store.view("s").unwrap().state["turns"][0]["status"],
        "in_progress"
    );
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t1", "status":"in_progress"}));
    let view = store.view("s").unwrap();
    assert_eq!(view.state["turns"][0]["status"], "in_progress");
    assert_eq!(view.state["session"]["status"]["activeTurnId"], "t1");
    assert!(!view.turn_generations.contains_key("t1"));
}

#[test]
fn a_new_generation_turn_survives_an_older_resume_snapshot() {
    let store = SessionStore::new();
    let _ = store
        .load(
            json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t1", "status":"in_progress"}));
    let _ = store.note_accepted_turn_from(2, "s", &json!({"id":"t2", "status":"in_progress"}));
    let _ = store.load_from(2, json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[{"id":"t1", "status":"interrupted"}], "history":[]}), LoadKind::Resume).unwrap().unwrap();
    let view = store.view("s").unwrap();
    let t2 = view.state["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "t2")
        .unwrap();
    assert_eq!(t2["status"], "in_progress");
    assert_eq!(view.state["session"]["status"]["activeTurnId"], "t2");
    assert!(!view.interrupted_turns.iter().any(|id| id == "t2"));
}

#[test]
fn tagged_resume_does_not_infer_unknown_old_turns() {
    let store = SessionStore::new();
    let _ = store.load(json!({"session":{"id":"s", "status":{"type":"running", "activeTurnId":"unknown"}}, "turns":[{"id":"unknown", "status":"in_progress"}], "history":[]}), LoadKind::New).unwrap();
    let _ = store
        .load_from(
            2,
            json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[]}),
            LoadKind::Resume,
        )
        .unwrap()
        .unwrap();
    let view = store.view("s").unwrap();
    assert_eq!(view.interrupted_turns, Vec::<String>::new());
    assert_eq!(
        view.state["turns"].as_array().unwrap().as_slice(),
        &[] as &[serde_json::Value]
    );
}

#[test]
fn tagged_resume_accepts_authoritative_completion_of_a_live_turn() {
    let store = SessionStore::new();
    let _ = store
        .load(
            json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let _ = store.note_accepted_turn_from(2, "s", &json!({"id":"t2", "status":"in_progress"}));
    let _ = store.load_from(2, json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[{"id":"t2", "status":"completed"}], "history":[]}), LoadKind::Resume).unwrap().unwrap();
    let view = store.view("s").unwrap();
    assert_eq!(view.state["turns"][0]["status"], "completed");
    assert_eq!(view.state["session"]["status"]["type"], "idle");
}

#[test]
fn replacement_marks_only_the_old_proven_turn_before_a_new_one() {
    let store = SessionStore::new();
    let _ = store
        .load(
            json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let sub = store.subscribe(64);
    let _ = sub.drain();
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t1", "status":"in_progress"}));
    assert!(store.advance_generation(2).is_some());
    let _ = store.note_accepted_turn_from(2, "s", &json!({"id":"t2", "status":"in_progress"}));
    let events = sub.drain();
    let old_interrupted = events.iter().position(|event| matches!(event, Delivery::TaggedChange(Change::TurnUpserted { turn, .. }, 1) if turn["id"] == "t1" && turn["status"] == "interrupted")).unwrap();
    let new_accepted = events.iter().position(|event| matches!(event, Delivery::TaggedChange(Change::TurnUpserted { turn, .. }, 2) if turn["id"] == "t2")).unwrap();
    assert!(old_interrupted < new_accepted, "{events:?}");
    let view = store.view("s").unwrap();
    assert_eq!(view.state["turns"][0]["status"], "interrupted");
    assert_eq!(view.state["turns"][1]["status"], "in_progress");
    assert_eq!(view.state["session"]["status"]["activeTurnId"], "t2");
    assert_eq!(view.interrupted_turns, vec!["t1"]);
    assert_eq!(view.turn_generations.get("t1"), Some(&1));
    assert_eq!(view.turn_generations.get("t2"), Some(&2));
}

#[test]
fn turn_event_overtaking_session_load_keeps_its_origin() {
    let store = SessionStore::new();
    let _ = store.apply_from(
        1,
        Notification::new(
            "turn/started",
            json!({"sessionId":"s", "eventId":1, "turn":{"id":"t1", "status":"in_progress"}}),
        ),
    );
    let state = json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[], "eventId":0});
    let _ = store.load_from(1, state, LoadKind::New).unwrap();
    assert_eq!(
        store.view("s").unwrap().turn_generations.get("t1"),
        Some(&1)
    );
    assert!(store.advance_generation(2).is_some());
    assert_eq!(
        store.view("s").unwrap().state["turns"][0]["status"],
        "interrupted"
    );
}

#[test]
fn tagged_same_producer_resume_discards_the_old_numbering() {
    let store = SessionStore::new();
    let state = |event_id| json!({"session":{"id":"s", "status":{"type":"idle"}, "updatedAt":0}, "turns":[], "history":[], "eventId":event_id});
    let _ = store
        .load_from(1, state(0), LoadKind::New)
        .unwrap()
        .unwrap();
    let patch = |id, operations| {
        Notification::new(
            "session/updated",
            json!({"sessionId":"s", "eventId":id, "patch":operations}),
        )
    };
    let _ = store.apply_from(1, patch(1, json!([{"op":"add","path":"/status/activeTurnId","value":"t"},{"op":"replace","path":"/status/type","value":"running"}])));
    for id in 2..9 {
        let _ = store.apply_from(
            1,
            patch(
                id,
                json!([{"op":"replace","path":"/updatedAt","value":1000+id}]),
            ),
        );
    }
    let _ = store.apply_from(1, patch(9, json!([{"op":"remove","path":"/status/activeTurnId"},{"op":"replace","path":"/status/type","value":"idle"}])));
    assert_eq!(store.view("s").unwrap().last_event_id, 9);
    let fence = store.resume_fence("s");
    let applied = store
        .load_resume_from(1, state(5), fence.as_ref())
        .unwrap()
        .unwrap();
    assert!(
        applied.actions.is_empty(),
        "old numbering must not replay: {applied:?}"
    );
    assert_eq!(store.view("s").unwrap().last_event_id, 5);
    let next = store.apply_from(
        1,
        patch(
            6,
            json!([{"op":"replace","path":"/updatedAt","value":4242}]),
        ),
    );
    assert_eq!(next.actions, [] as [vw_session::Action; 0]);
    assert_eq!(store.view("s").unwrap().state["session"]["updatedAt"], 4242);
    let duplicate = store.apply_from(
        1,
        patch(
            6,
            json!([{"op":"replace","path":"/updatedAt","value":9999}]),
        ),
    );
    assert_eq!(duplicate.changes, [] as [Change; 0]);
    assert_eq!(store.view("s").unwrap().state["session"]["updatedAt"], 4242);
    let gap = store.apply_from(
        1,
        patch(8, json!([{"op":"replace","path":"/updatedAt","value":8}])),
    );
    assert!(
        !gap.actions.is_empty(),
        "missing event 7 must request resync"
    );
}

#[test]
fn resume_keeps_a_new_numbered_event_that_overtook_its_reply() {
    let store = SessionStore::new();
    let state = |id| json!({"session":{"id":"s", "status":{"type":"idle"}, "updatedAt":0}, "turns":[], "history":[], "eventId":id});
    let _ = store
        .load_from(1, state(9), LoadKind::New)
        .unwrap()
        .unwrap();
    let fence = store.resume_fence("s");
    let event = Notification::new(
        "session/updated",
        json!({"sessionId":"s", "eventId":6, "patch":[{"op":"replace", "path":"/updatedAt", "value":42}]}),
    );
    let _ = store.apply_from(1, event);
    assert_eq!(store.view("s").unwrap().last_event_id, 9); // duplicate under the old numbering
    let applied = store
        .load_resume_from(1, state(5), fence.as_ref())
        .unwrap()
        .unwrap();
    assert_eq!(applied.actions, [] as [vw_session::Action; 0]);
    let view = store.view("s").unwrap();
    assert_eq!(view.last_event_id, 6);
    assert_eq!(view.state["session"]["updatedAt"], 42);
}

#[test]
fn same_producer_reset_keeps_a_proven_live_turn_and_post_fence_start() {
    let store = SessionStore::new();
    let state = |id| json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[], "eventId":id});
    let _ = store
        .load_from(1, state(9), LoadKind::New)
        .unwrap()
        .unwrap();
    let fence = store.resume_fence("s");
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t2", "status":"in_progress"}));
    let _ = store.apply_from(
        1,
        Notification::new(
            "turn/started",
            json!({"sessionId":"s", "eventId":6, "turn":{"id":"t2", "status":"in_progress"}}),
        ),
    );
    let _ = store
        .load_resume_from(1, state(5), fence.as_ref())
        .unwrap()
        .unwrap();
    let view = store.view("s").unwrap();
    assert_eq!(view.last_event_id, 6);
    assert_eq!(view.state["session"]["status"]["activeTurnId"], "t2");
    assert!(
        view.state["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "t2" && t["status"] == "in_progress")
    );
}

#[test]
fn replacement_event_numbering_and_delayed_resume_stay_in_the_new_producer() {
    let store = SessionStore::new();
    let old = json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[], "eventId":40});
    let _ = store.load_from(1, old, LoadKind::New).unwrap().unwrap();
    let fence = store.resume_fence("s");
    assert!(store.advance_generation(2).is_some());
    let start = Notification::new(
        "turn/started",
        json!({"sessionId":"s", "eventId":1, "turn":{"id":"t2", "status":"in_progress"}}),
    );
    let first = store.apply_from(2, start.clone());
    assert!(
        first.changes.iter().any(
            |change| matches!(change, Change::TurnUpserted { turn, .. } if turn["id"] == "t2")
        ),
        "{first:?}"
    );
    let duplicate = store.apply_from(2, start);
    assert_eq!(duplicate.changes, [] as [Change; 0]);
    let gap = store.apply_from(
        2,
        Notification::new(
            "turn/completed",
            json!({"sessionId":"s", "eventId":3, "turn":{"id":"t2", "status":"completed"}}),
        ),
    );
    assert!(
        !gap.actions.is_empty(),
        "same-producer gap must request resync"
    );
    let resumed = json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[], "eventId":0});
    let _ = store
        .load_resume_from(2, resumed, fence.as_ref())
        .unwrap()
        .unwrap();
    let view = store.view("s").unwrap();
    assert!(
        view.state["turns"]
            .as_array()
            .unwrap()
            .iter()
            .any(|turn| turn["id"] == "t2" && turn["status"] == "in_progress"),
        "{view:?}"
    );
    assert!(view.resync_pending, "the missing event 2 must remain a gap");
}

#[test]
fn replacing_producer_returns_the_boundary_turn_to_the_caller() {
    let store = SessionStore::new();
    let _ = store
        .load(
            json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let _ = store.note_accepted_turn_from(1, "s", &json!({"id":"t1", "status":"in_progress"}));
    let applied = store.apply_from(2, Notification::new("warning", json!({"sessionId":"s"})));
    assert!(applied.changes.iter().any(|change| matches!(change, Change::TurnUpserted { turn, .. } if turn["id"] == "t1" && turn["status"] == "interrupted")), "{applied:?}");
}

#[test]
fn old_generation_snapshot_and_event_cannot_replace_new_state() {
    let store = SessionStore::new();
    let state = json!({"session":{"id":"s", "status":{"type":"idle"}}, "turns":[], "history":[], "eventId":0});
    let _ = store.load_from(2, state, LoadKind::New).unwrap();
    let _ = store.note_accepted_turn_from(2, "s", &json!({"id":"t2", "status":"in_progress"}));
    let old_snapshot = json!({"session":{"id":"s", "status":{"type":"running", "activeTurnId":"t1"}}, "turns":[], "history":[], "eventId":500});
    assert!(
        store
            .load_from(1, old_snapshot, LoadKind::Read)
            .unwrap()
            .is_none()
    );
    let _ = store.apply_from(1, Notification::new("session/updated", json!({"sessionId":"s", "eventId":1, "patch":[{"op":"replace", "path":"/status", "value":{"type":"idle"}}]})));
    assert_eq!(
        store.view("s").unwrap().state["session"]["status"]["activeTurnId"],
        "t2"
    );
}
