use serde_json::json;

use crate::{Notification, SessionStore, session::EVENT_LOG_CAP};

#[test]
fn retained_duplicate_start_keeps_its_origin_until_its_last_eviction() {
    let store = SessionStore::new();
    for i in 0..=EVENT_LOG_CAP {
        let id = if i < 2 {
            "same".to_owned()
        } else {
            format!("t{i}")
        };
        let _ = store.apply_from(
            1,
            Notification::new(
                "turn/started",
                json!({
                    "sessionId":"s", "eventId":i + 1, "turn":{"id":id, "status":"in_progress"}
                }),
            ),
        );
    }
    store.with(|inner| assert_eq!(inner.pending_turn_generations["s"].get("same"), Some(&1)));
    let _ = store.apply_from(1, Notification::new("turn/started", json!({
        "sessionId":"s", "eventId":EVENT_LOG_CAP + 2, "turn":{"id":"last", "status":"in_progress"}
    })));
    store.with(|inner| assert!(!inner.pending_turn_generations["s"].contains_key("same")));
}

#[test]
fn malformed_new_reply_does_not_admit_and_old_malformed_reply_is_ignored() {
    let store = SessionStore::new();
    let _ = store.advance_generation(1).unwrap();
    assert!(
        store
            .load_from(2, json!({}), crate::LoadKind::Read)
            .is_err()
    );
    assert_eq!(store.generation(), Some(1));
    let _ = store.advance_generation(2).unwrap();
    assert!(matches!(
        store.load_from(1, json!({}), crate::LoadKind::Read),
        Ok(None)
    ));
}

#[test]
fn evicted_early_events_do_not_retain_their_origins() {
    let store = SessionStore::new();
    for i in 0..=EVENT_LOG_CAP {
        let _ = store.apply_from(1, Notification::new("turn/started", json!({
            "sessionId":"s", "eventId":i + 1, "turn":{"id":format!("t{i}"), "status":"in_progress"}
        })));
    }
    store.with(|inner| {
        let origins = inner.pending_turn_generations.get("s").unwrap();
        assert_eq!(origins.len(), EVENT_LOG_CAP);
        assert!(!origins.contains_key("t0"));
        assert!(origins.contains_key(&format!("t{EVENT_LOG_CAP}")));
    });
}
