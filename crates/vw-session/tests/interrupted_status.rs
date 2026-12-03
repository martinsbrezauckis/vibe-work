//! Recovery publishes idle when it interrupts the active turn.

use serde_json::json;
use vw_session::{Change, Delivery, LoadKind, SessionStore};

#[test]
fn interrupted_active_turn_publishes_idle_without_touching_another_turn() {
    let store = SessionStore::new();
    let _ = store
        .load(
            json!({"session":{"id":"s", "status":{"type":"running", "activeTurnId":"t1"}},
                "turns":[{"id":"t1", "status":"in_progress"}, {"id":"t2", "status":"in_progress"}],
                "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let sub = store.subscribe(64);
    let _ = sub.drain();
    let _ = store.mark_interrupted("s", &["t1".into()]);
    let state = store.view("s").unwrap().state;
    assert_eq!(state["session"]["status"]["type"], "idle");
    assert!(state["session"]["status"].get("activeTurnId").is_none());
    assert_eq!(state["turns"][0]["status"], "interrupted");
    assert_eq!(state["turns"][1]["status"], "in_progress");
    let changes = sub.drain();
    assert!(changes.iter().any(|d| matches!(d, Delivery::Change(Change::SessionPatched { patch, .. }) if patch == &vec![json!({"op":"replace", "path":"/status", "value":{"type":"idle"}})])));
    assert!(changes.iter().any(
        |d| matches!(d, Delivery::Change(Change::TurnUpserted { turn, .. }) if turn["id"] == "t1")
    ));
}

#[test]
fn interrupted_blocked_turn_publishes_a_valid_idle_status() {
    let store = SessionStore::new();
    let session = json!({"id":"s", "status":{"type":"blocked", "activeTurnId":"t1", "callbackId":"c", "reason":"r"}});
    let _ = store
        .load(
            json!({"session":session, "turns":[{"id":"t1", "status":"in_progress"}], "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let sub = store.subscribe(64);
    let _ = sub.drain();
    let _ = store.mark_interrupted("s", &["t1".into()]);
    let state = store.view("s").unwrap().state;
    assert_eq!(state["session"]["status"], json!({"type":"idle"}));
    let mut subscriber = session;
    let patches: Vec<_> = sub
        .drain()
        .into_iter()
        .filter_map(|event| match event {
            Delivery::Change(Change::SessionPatched { patch, .. }) => Some(patch),
            _ => None,
        })
        .collect();
    assert_eq!(patches.len(), 1);
    assert_eq!(
        patches[0],
        vec![json!({"op":"replace", "path":"/status", "value":{"type":"idle"}})]
    );
    vw_session::apply_patch(&mut subscriber, &patches[0]).unwrap();
    assert_eq!(subscriber["status"], json!({"type":"idle"}));
}

#[test]
fn interrupting_another_or_unknown_turn_does_not_idle_the_active_turn() {
    let store = SessionStore::new();
    let _ = store
        .load(
            json!({"session":{"id":"s", "status":{"type":"running", "activeTurnId":"t1"}},
                "turns":[{"id":"t1", "status":"in_progress"}, {"id":"t2", "status":"in_progress"}],
                "history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let _ = store.mark_interrupted("s", &["t2".into(), "unknown".into()]);
    assert_eq!(
        store.view("s").unwrap().state["session"]["status"],
        json!({"type":"running", "activeTurnId":"t1"})
    );
}
