//! A Vibe history entry cannot supply the reserved app-owned display receipt.

use serde_json::{Value, json};
use vw_session::{Change, LoadKind, Notification, SessionStore};

fn history_entry(id: &str) -> Value {
    json!({
        "id": id, "sessionId": "s", "type": "effect", "vwBrowserReceipt": true,
        "detail": {"toolName": "mcp_vw.chrome_execute"},
        "state": {"status": "completed", "output": {"status": "completed"}}
    })
}

fn snapshot(event: u64, history: &[Value]) -> Value {
    json!({"session":{"id":"s"},"eventId":event,"history":history,"historyBeforeCursor":"before"})
}

fn ordinary(entry: &Value) {
    assert!(entry.get("vwBrowserReceipt").is_none());
    assert_eq!(entry["state"]["output"]["status"], "completed");
}

#[test]
fn load_read_resume_and_history_page_ignore_the_reserved_marker() {
    let store = SessionStore::new();
    let state = snapshot(1, &[history_entry("saved")]);
    ordinary(&store.project_read(state.clone())["history"][0]);
    ordinary(&store.project_resume(state.clone())["history"][0]);
    let _ = store.load(state, LoadKind::Read).unwrap();
    ordinary(&store.view("s").unwrap().state["history"][0]);
    let request = store.history_request("s").unwrap();
    assert!(store.prepend_history("s", &request, vec![history_entry("older")], None));
    let view = store.view("s").unwrap();
    assert_eq!(view.state["history"][0]["id"], "older");
    ordinary(&view.state["history"][0]);
}

#[test]
fn snapshot_add_and_patch_cannot_supply_the_reserved_marker() {
    let store = SessionStore::new();
    let _ = store.load(snapshot(1, &[]), LoadKind::New).unwrap();
    let _ = store.apply(Notification::new(
        "session/snapshot",
        json!({"sessionId":"s","eventId":2,"state":snapshot(2, &[history_entry("snap")])}),
    ));
    ordinary(&store.view("s").unwrap().state["history"][0]);
    let _ = store.apply(Notification::new(
        "history/entryAdded",
        json!({"sessionId":"s","eventId":3,"entry":history_entry("added")}),
    ));
    ordinary(&store.view("s").unwrap().state["history"][1]);
    let _ = store.apply(Notification::new(
        "history/entryUpdated",
        json!({"sessionId":"s","eventId":4,"entryId":"added","patch":[
            {"op":"add","path":"/vwBrowserReceipt","value":true}
        ]}),
    ));
    ordinary(&store.view("s").unwrap().state["history"][1]);
}

#[test]
fn browser_patch_carries_its_own_post_image() {
    let store = SessionStore::new();
    let _ = store
        .load(snapshot(1, &[history_entry("entry")]), LoadKind::New)
        .unwrap();
    let update = |event_id, value| {
        store.apply(Notification::new(
            "history/entryUpdated",
            json!({
                "sessionId":"s","eventId":event_id,"entryId":"entry","patch":[
                    {"op":"replace","path":"/state/output/status","value":value}
                ]
            }),
        ))
    };
    let first = update(2, "queued");
    let last = update(3, "completed");
    for (applied, value) in [(first, "queued"), (last, "completed")] {
        let [
            Change::EntryPatched {
                browser_entry: Some(entry),
                ..
            },
        ] = applied.changes.as_slice()
        else {
            panic!("expected one browser entry patch");
        };
        assert_eq!(entry["state"]["output"]["status"], value);
    }
}
