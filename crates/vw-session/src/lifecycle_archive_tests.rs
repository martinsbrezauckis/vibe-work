//! Archive receipts, listing order, and passive read regression checks for the session store.

use serde_json::{Value, json};

use crate::{LoadKind, Notification, SessionStore};

fn state(id: &str, archive: &Value, event: u64) -> Value {
    json!({"session":{"id":id,"archivedAt":archive,"title":"before"},
        "eventId":event,"history":[],"turns":[]})
}

fn archive_event(id: &str, event: u64, archive: &Value) -> Notification {
    Notification::new(
        "session/updated",
        json!({"sessionId":id,"eventId":event,"patch":[
            {"op":"replace","path":"/archivedAt","value":archive},
            {"op":"replace","path":"/title","value":"live title"}
        ]}),
    )
}

#[test]
fn an_unarchive_ack_survives_two_passive_reads_and_keeps_newer_transcript_state() {
    let store = SessionStore::new();
    let stale = state("copy", &json!(123), 4);
    let _ = store.load(stale.clone(), LoadKind::Read).unwrap();
    store.confirm_archive("copy", None, None);
    let _ = store.apply(Notification::new(
        "session/updated",
        json!({"sessionId":"copy",
        "eventId":5,"patch":[{"op":"replace","path":"/title","value":"new title"}]}),
    ));
    for _ in 0..2 {
        let mut projected = store.project_read(stale.clone());
        store.project_archive(&mut projected);
        let _ = store.load(projected.clone(), LoadKind::Read).unwrap();
        assert_eq!(projected["session"]["archivedAt"], Value::Null);
        assert_eq!(projected["session"]["title"], "new title");
        assert_eq!(store.view("copy").unwrap().last_event_id, 5);
    }
}

#[test]
fn a_list_started_before_rearchive_cannot_undo_that_chat_or_change_another_chat() {
    let store = SessionStore::new();
    store.confirm_archive("copy", None, None);
    let old_list = store.begin_archive_listing();
    store.confirm_archive("copy", Some(987), None);
    let old = [
        json!({"id":"copy","archivedAt":null}),
        json!({"id":"other","archivedAt":333}),
    ];
    let rows = store.reconcile_listing(&old, old_list, None);
    assert_eq!(rows[0].session["archivedAt"], 987);
    assert_eq!(rows[1].session["archivedAt"], 333);
    let early = store.begin_archive_listing();
    let late = store.begin_archive_listing();
    let newer = [json!({"id":"copy","archivedAt":654})];
    assert_eq!(
        store.reconcile_listing(&newer, late, None)[0].session["archivedAt"],
        654
    );
    assert_eq!(
        store.reconcile_listing(&old, early, None)[0].session["archivedAt"],
        654
    );
}

#[test]
fn the_first_read_of_an_unarchived_list_only_chat_keeps_the_ack_and_other_buffered_fields() {
    let store = SessionStore::new();
    let prep = store.begin_archive_listing();
    let _ = store.apply(archive_event("copy", 1, &json!(321)));
    store.confirm_archive("copy", None, None);
    let rows = store.reconcile_listing(&[json!({"id":"copy","archivedAt":321})], prep, None);
    assert_eq!(rows[0].session["archivedAt"], Value::Null);
    let _ = store
        .load(state("copy", &json!(321), 0), LoadKind::Read)
        .unwrap();
    let view = store.view("copy").unwrap();
    assert_eq!(view.state["session"]["archivedAt"], Value::Null);
    assert_eq!(view.state["session"]["title"], "live title");
    assert_eq!(view.last_event_id, 1);
}

#[test]
fn a_late_channel_patch_cannot_undo_a_receipt_and_a_fresh_list_can_update_it() {
    let store = SessionStore::new();
    let _ = store
        .load(state("copy", &json!(123), 3), LoadKind::Read)
        .unwrap();
    let old_list = store.begin_archive_listing();
    store.confirm_archive("copy", None, None);
    let _ = store.apply(archive_event("copy", 4, &json!(123)));
    let view = store.view("copy").unwrap();
    assert_eq!(view.state["session"]["archivedAt"], Value::Null);
    assert_eq!(view.state["session"]["title"], "live title");
    assert_eq!(view.last_event_id, 4);
    let stale = [json!({"id":"copy","archivedAt":123})];
    assert_eq!(
        store.reconcile_listing(&stale, old_list, None)[0].session["archivedAt"],
        Value::Null
    );
    let rearchived = [json!({"id":"copy","archivedAt":765})];
    let current_list = store.begin_archive_listing();
    assert_eq!(
        store.reconcile_listing(&rearchived, current_list, None)[0].session["archivedAt"],
        765
    );
    let mut read = state("copy", &Value::Null, 4);
    store.project_archive(&mut read);
    assert_eq!(read["session"]["archivedAt"], 765);
}

#[test]
fn a_replaced_producer_and_a_deleted_chat_drop_old_archive_observations() {
    let store = SessionStore::new();
    let _ = store.advance_generation(4);
    store.confirm_archive("copy", None, Some(4));
    let _ = store.advance_generation(5);
    store.confirm_archive("copy", None, Some(4));
    let mut read = state("copy", &json!(321), 0);
    store.project_archive(&mut read);
    assert_eq!(read["session"]["archivedAt"], 321);
    store.confirm_archive("copy", None, Some(5));
    let _ = store.remove("copy");
    store.project_archive(&mut read);
    assert_eq!(read["session"]["archivedAt"], 321);
}
