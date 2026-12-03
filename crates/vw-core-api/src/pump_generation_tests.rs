//! Replacement must invalidate a previously captured continuation in the Stop book.
use super::{Arc, BTreeMap, BTreeSet, Item, JoinSet, Pump, ResyncBudget, Shared, mpsc};
use serde_json::json;
use vw_session::LoadKind;

fn test_pump(shared: &Arc<Shared>) -> Pump {
    let (items, _rx) = mpsc::channel(8);
    Pump {
        weak: Arc::downgrade(shared),
        generation: 1,
        boundary_seen: BTreeSet::new(),
        items,
        resyncs: JoinSet::new(),
        browser_releases: JoinSet::new(),
        later: BTreeMap::new(),
        in_flight: BTreeSet::new(),
        queued: BTreeSet::new(),
        open_callbacks: BTreeMap::new(),
        budget: ResyncBudget::standard(),
    }
}

#[tokio::test]
async fn replacement_invalidates_old_ticket_without_invalidating_new_turn() {
    let core = crate::offline_core::start("replacement-stop-ticket").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let started =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    pump.after_apply(shared, &started);
    let old = crate::stops::turn_generation(shared, "s", Some("t1"));
    assert!(pump.inbound(Item {
        key: None,
        generation: 2,
        inbound: None,
        lagged: false
    }));
    assert_eq!(crate::stops::test_live_turn(shared, "s"), None);
    let t2 =
        shared
            .store
            .note_accepted_turn_from(2, "s", &json!({"id":"t2","status":"in_progress"}));
    pump.after_apply(shared, &t2);
    let live = crate::stops::turn_generation(shared, "s", Some("t2"));
    let params = json!({"sessionId":"s"});
    assert!(crate::stops::still(shared, Some(old), "turn/start", &params).is_err());
    assert!(crate::stops::still(shared, Some(live), "turn/start", &params).is_ok());
    core.shutdown().await;
}

#[tokio::test]
async fn new_receipt_before_boundary_survives_once_only_delivery() {
    let core = crate::offline_core::start("replacement-new-before-delivery").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let t1 =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    pump.after_apply(shared, &t1);
    let old = crate::stops::turn_generation(shared, "s", Some("t1"));
    let hook = crate::stops::hook_ticket(shared, "s", "s").unwrap();
    let boundary = shared.store.advance_generation(2).unwrap();
    // Ticket checks consult the store even before the queued boundary is delivered.
    let params = json!({"sessionId":"s"});
    assert!(crate::stops::still(shared, Some(old), "turn/start", &params).is_err());
    assert!(crate::stops::hook_ticket_still(shared, "s", "s", hook).is_err());
    let at_send = crate::stops::generation(shared, "s");
    crate::stops::sent_from(
        shared,
        None,
        at_send,
        "turn/start",
        &params,
        &json!({"turn":{"id":"t2","status":"in_progress"}}),
        Some(2),
    );
    let live = crate::stops::turn_generation(shared, "s", Some("t2"));
    pump.after_apply(shared, &boundary);
    assert_eq!(
        crate::stops::test_live_turn(shared, "s").as_deref(),
        Some("t2")
    );
    assert!(crate::stops::still(shared, Some(live), "turn/start", &params).is_ok());
    pump.after_apply(shared, &boundary);
    assert_eq!(
        crate::stops::test_live_turn(shared, "s").as_deref(),
        Some("t2")
    );
    assert!(crate::stops::still(shared, Some(live), "turn/start", &params).is_ok());
    core.shutdown().await;
}

#[tokio::test]
async fn new_event_before_boundary_replaces_old_stop_record() {
    let core = crate::offline_core::start("replacement-event-before-delivery").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let t1 =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    pump.after_apply(shared, &t1);
    let boundary = shared.store.advance_generation(2).unwrap();
    let t2 =
        shared
            .store
            .note_accepted_turn_from(2, "s", &json!({"id":"t2","status":"in_progress"}));
    pump.after_apply(shared, &t2);
    assert_eq!(
        crate::stops::test_live_turn(shared, "s").as_deref(),
        Some("t2")
    );
    let live = crate::stops::turn_generation(shared, "s", Some("t2"));
    pump.after_apply(shared, &boundary);
    assert_eq!(
        crate::stops::test_live_turn(shared, "s").as_deref(),
        Some("t2")
    );
    assert!(
        crate::stops::still(shared, Some(live), "turn/start", &json!({"sessionId":"s"})).is_ok()
    );
    core.shutdown().await;
}

#[tokio::test]
async fn new_ticket_before_boundary_delivery_remains_valid() {
    let core = crate::offline_core::start("replacement-ticket-before-delivery").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let t1 =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    pump.after_apply(shared, &t1);
    let boundary = shared.store.advance_generation(2).unwrap();
    let fresh = crate::stops::generation(shared, "s");
    pump.after_apply(shared, &boundary);
    assert!(
        crate::stops::still(shared, Some(fresh), "turn/start", &json!({"sessionId":"s"})).is_ok()
    );
    core.shutdown().await;
}

#[tokio::test]
async fn old_terminal_event_cannot_invalidate_a_new_generation_ticket() {
    let core = crate::offline_core::start("replacement-old-terminal-before-delivery").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let t1 =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    pump.after_apply(shared, &t1);
    let late = shared.store.apply_from(
        1,
        vw_session::Notification::new(
            "turn/completed",
            json!({"sessionId":"s", "eventId":1, "turn":{"id":"t1", "status":"interrupted"}}),
        ),
    );
    assert!(
        late.changes
            .iter()
            .any(|change| matches!(change, vw_session::Change::TurnUpserted { .. }))
    );
    let _ = shared.store.advance_generation(2).unwrap();
    let fresh = crate::stops::generation(shared, "s");
    pump.after_apply(shared, &late);
    assert!(
        crate::stops::still(shared, Some(fresh), "turn/start", &json!({"sessionId":"s"})).is_ok()
    );
    core.shutdown().await;
}

#[tokio::test]
async fn reverse_order_boundaries_deliver_each_terminal_effect_once() {
    let core = crate::offline_core::start("replacement-boundaries-reversed").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let t1 =
        shared
            .store
            .note_accepted_turn_from(1, "s", &json!({"id":"t1","status":"in_progress"}));
    pump.after_apply(shared, &t1);
    let g2 = shared.store.advance_generation(2).unwrap();
    let g3 = shared.store.advance_generation(3).unwrap();
    // Both admissions have released the store lock. G3 can enqueue before G2.
    pump.after_apply(shared, &g3);
    assert_eq!(crate::stops::test_ended_turn(shared, "s"), None);
    pump.after_apply(shared, &g2);
    assert_eq!(
        crate::stops::test_ended_turn(shared, "s").as_deref(),
        Some("t1")
    );
    pump.after_apply(shared, &g2);
    assert_eq!(
        crate::stops::test_ended_turn(shared, "s").as_deref(),
        Some("t1")
    );
    core.shutdown().await;
}

#[tokio::test]
async fn old_applied_running_event_cannot_revive_after_later_admission() {
    let core = crate::offline_core::start("replacement-late-applied-event").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let _ = shared.store.advance_generation(1).unwrap();
    let b2 = shared.store.advance_generation(2).unwrap();
    pump.after_apply(shared, &b2);
    let late =
        shared
            .store
            .note_accepted_turn_from(2, "s", &json!({"id":"t2","status":"in_progress"}));
    let b3 = shared.store.advance_generation(3).unwrap();
    pump.after_apply(shared, &b3);
    pump.after_apply(shared, &late);
    assert_eq!(crate::stops::test_live_turn(shared, "s"), None);
    core.shutdown().await;
}

#[tokio::test]
async fn boundary_ends_a_receipt_not_yet_observed_in_store() {
    let core = crate::offline_core::start("replacement-unobserved-receipt").await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s","status":{"type":"idle"}},"turns":[],"history":[]}),
            LoadKind::New,
        )
        .unwrap();
    let mut pump = test_pump(shared);
    let _ = shared.store.advance_generation(1).unwrap();
    let params = json!({"sessionId":"s"});
    let at_send = crate::stops::generation(shared, "s");
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let sender_barrier = barrier.clone();
    let sender_shared = shared.clone();
    let sender_params = params.clone();
    let sender = tokio::spawn(async move {
        crate::stops::sent_from(
            &sender_shared,
            None,
            at_send,
            "turn/start",
            &sender_params,
            &json!({"turn":{"id":"t1","status":"in_progress"}}),
            Some(1),
        );
        sender_barrier.wait().await;
    });
    barrier.wait().await; // The G1 Stop-book write completed, but observe_from has not run.
    sender.await.unwrap();
    let old = crate::stops::turn_generation(shared, "s", Some("t1"));
    let boundary = shared.store.advance_generation(2).unwrap();
    assert_eq!(boundary.changes, [] as [vw_session::Change; 0]);
    assert!(crate::stops::still(shared, Some(old), "turn/start", &params).is_err());
    pump.after_apply(shared, &boundary);
    assert_eq!(crate::stops::test_live_turn(shared, "s"), None);
    let at_send = crate::stops::generation(shared, "s");
    crate::stops::sent_from(
        shared,
        None,
        at_send,
        "turn/start",
        &params,
        &json!({"turn":{"id":"t2","status":"in_progress"}}),
        Some(2),
    );
    pump.after_apply(shared, &boundary);
    assert_eq!(
        crate::stops::test_live_turn(shared, "s").as_deref(),
        Some("t2")
    );
    core.shutdown().await;
}
