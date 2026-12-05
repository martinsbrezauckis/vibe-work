//! Every route that sends new work to a chat, with a save before it and with a save landing at each wait: none
//! of them goes out while the chat still holds older instructions.
use super::{Rig, S1, S4, never_sent, refused, sent_before};

/// The requests that start or change agent work. Answers to a card (`callback/result`) and a steer into the turn
/// that already runs are not new work and are not in this list.
const ROUTES: [&str; 10] = [
    "turn/start",
    "turn/retry",
    "session/turn/enqueue",
    "session/shellCommand",
    "session/turn/queue/replace",
    "session/context/inject",
    "session/turn/queue/resume",
    "loops/create",
    "loops/run",
    "session/compact",
];

fn name(prefix: &str, method: &str) -> String {
    format!("{prefix}-{}", method.replace('/', "-"))
}

#[tokio::test]
async fn a_chat_with_older_instructions_is_switched_before_each_route_sends() {
    for method in ROUTES {
        let rig = Rig::new(&name("route-stale", method)).await;
        rig.attach("used-open").await;
        rig.save().await;
        rig.send_with(method, "used-open").await.unwrap();
        sent_before(&rig.methods("used-open"), "session/stop", method);
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_save_during_the_first_resume_sends_nothing_on_any_route() {
    for method in ROUTES {
        let rig = Rig::new(&name("route-resume", method)).await;
        rig.hold("session/resume");
        let mut sending = rig.send_task(method, "used-open");
        tokio::select! {
            () = rig.reached("session/resume") => {}
            ended = &mut sending => panic!("{method} ended before its resume was held: {ended:?}"),
        }
        rig.save().await;
        rig.release("session/resume");
        refused(sending.await.unwrap(), S4);
        never_sent(&rig.methods("used-open"), method);
        assert!(
            rig.core.shared.channels.has_channel("used-open"),
            "{method}: the refusal left the chat open"
        );
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_save_during_the_stop_is_part_of_the_reopen_on_every_route() {
    for method in ROUTES {
        let rig = Rig::new(&name("route-stop", method)).await;
        rig.attach("used-open").await;
        rig.save().await;
        rig.hold("session/stop");
        let sending = rig.send_task(method, "used-open");
        rig.reached("session/stop").await;
        rig.save().await;
        rig.release("session/stop");
        sending.await.unwrap().unwrap();
        let methods = rig.methods("used-open");
        sent_before(&methods, "session/stop", method);
        assert_eq!(rig.count("session/stop", "used-open"), 1, "{method}");
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_save_between_the_last_check_and_the_send_sends_nothing_on_each_route_that_reads_the_model_first()
 {
    for method in [
        "turn/start",
        "turn/retry",
        "session/turn/enqueue",
        "session/turn/queue/resume",
    ] {
        let rig = Rig::new(&name("route-model", method)).await;
        rig.attach("used-open").await;
        rig.hold("runtime/read");
        let sending = rig.send_task(method, "used-open");
        rig.reached("runtime/read").await;
        rig.save().await;
        rig.release("runtime/read");
        refused(sending.await.unwrap(), S4);
        never_sent(&rig.methods("used-open"), method);
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_busy_chat_with_older_instructions_is_sent_no_new_work_on_any_route() {
    for method in ROUTES {
        let rig = Rig::new(&name("route-busy", method)).await;
        rig.attach("busy-open").await;
        rig.save().await;
        refused(rig.send_with(method, "busy-open").await, S1);
        never_sent(&rig.methods("busy-open"), method);
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_stale_busy_chat_refuses_save_and_drain_but_releases_the_edit() {
    let rig = Rig::new("queued-edit-stale").await;
    let id = "busy-open";
    rig.attach(id).await;
    rig.core
        .forward(
            crate::Origin::Ui,
            "session/turn/queue/edit/start",
            serde_json::json!({
                "sessionId":id,"queueItemId":"q1","editId":"edit1"
            }),
            None,
        )
        .await
        .unwrap();
    rig.save().await;
    let result = rig
        .core
        .forward(
            crate::Origin::Ui,
            "session/turn/queue/edit/save",
            serde_json::json!({
                "sessionId":id,"queueItemId":"q1","editId":"edit1","idempotencyKey":"save1",
                "entries":[{"role":"user","content":[{"type":"text","text":"replacement draft"}]}]
            }),
            None,
        )
        .await;
    refused(result, S1);
    never_sent(&rig.methods(id), "session/turn/queue/edit/save");
    let cancel = rig
        .core
        .forward(
            crate::Origin::Ui,
            "session/turn/queue/edit/cancel",
            serde_json::json!({
                "sessionId":id,"queueItemId":"q1","editId":"edit1"
            }),
            None,
        )
        .await;
    let methods = rig.methods(id);
    never_sent(&methods, "session/turn/queue/edit/cancel");
    assert_eq!(rig.count("session/turn/queue/edit/abandon", id), 1);
    assert_eq!(rig.core.shared.queue_edits.edit_id(id, "q1"), None);
    refused(rig.send_with("session/turn/queue/resume", id).await, S1);
    never_sent(&rig.methods(id), "session/turn/queue/resume");
    rig.finish().await;
    cancel.expect("successful stale-edit cleanup should finish Cancel");
}

#[tokio::test]
async fn a_stale_queued_edit_never_reopens_even_if_its_queue_snapshot_is_missing() {
    let rig = Rig::new("queued-edit-unknown-queue").await;
    let id = "used-open";
    rig.attach(id).await;
    rig.save().await;
    let result = rig
        .core
        .forward(
            crate::Origin::Ui,
            "session/turn/queue/edit/save",
            serde_json::json!({
                "sessionId":id,"queueItemId":"q1","editId":"edit1","idempotencyKey":"save1",
                "entries":[{"role":"user","content":[{"type":"text","text":"replacement draft"}]}]
            }),
            None,
        )
        .await;
    refused(result, super::S5);
    never_sent(&rig.methods(id), "session/stop");
    never_sent(&rig.methods(id), "session/turn/queue/edit/save");
    rig.finish().await;
}

#[tokio::test]
async fn a_detached_queued_edit_is_not_reopened_or_committed() {
    let rig = Rig::new("queued-edit-detached").await;
    let id = "used-open";
    rig.attach(id).await;
    assert!(rig.core.shared.channels.close(id).await);
    rig.save().await;
    let resumes = rig.count("session/resume", id);
    let result = rig
        .core
        .forward(
            crate::Origin::Ui,
            "session/turn/queue/edit/save",
            serde_json::json!({
                "sessionId":id,"queueItemId":"q1","editId":"edit1","idempotencyKey":"save1",
                "entries":[{"role":"user","content":[{"type":"text","text":"replacement draft"}]}]
            }),
            None,
        )
        .await;
    refused(result, super::S5);
    assert_eq!(rig.count("session/resume", id), resumes);
    never_sent(&rig.methods(id), "session/turn/queue/edit/save");
    rig.finish().await;
}

#[tokio::test]
async fn a_steer_into_the_running_turn_still_reaches_a_busy_chat_with_older_instructions() {
    let rig = Rig::new("route-steer").await;
    rig.attach("busy-open").await;
    rig.save().await;
    rig.send_with("turn/steer", "busy-open").await.unwrap();
    assert_eq!(rig.count("turn/steer", "busy-open"), 1);
    never_sent(&rig.methods("busy-open"), "session/stop");
    rig.finish().await;
}

#[tokio::test]
async fn an_app_continuation_is_switched_first_like_a_message() {
    // The app sends a turn itself after the tools of a chat were switched (`on_demand`); it uses the same checks.
    let rig = Rig::new("route-continuation").await;
    rig.attach("used-open").await;
    rig.save().await;
    let generation = crate::stops::generation(&rig.core.shared, "used-open");
    rig.core
        .forward_unless_stopped(
            "turn/start",
            super::rig::params("turn/start", "used-open"),
            generation,
        )
        .await
        .unwrap();
    sent_before(&rig.methods("used-open"), "session/stop", "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_raw_resume_and_a_fork_of_a_stale_chat_switch_it_first() {
    let rig = Rig::new("route-resume-fork").await;
    rig.attach("used-open").await;
    rig.save().await;
    rig.send_with("session/resume", "used-open").await.unwrap();
    let methods = rig.methods("used-open");
    let stop = methods.iter().position(|m| m == "session/stop").unwrap();
    let last_resume = methods.iter().rposition(|m| m == "session/resume").unwrap();
    assert!(stop < last_resume, "{methods:?}");
    // A fork names its source; the source is switched before it is copied.
    let other = Rig::new("route-fork").await;
    other.attach("used-src").await;
    other.save().await;
    other
        .core
        .forward(
            crate::Origin::Ui,
            "session/fork",
            serde_json::json!({"sourceSessionId":"used-src"}),
            None,
        )
        .await
        .unwrap();
    sent_before(&other.methods("used-src"), "session/stop", "session/fork");
    other.finish().await;
    rig.finish().await;
}

#[tokio::test]
async fn a_stuck_chat_is_refused_as_stuck_and_not_switched() {
    let rig = Rig::new("route-stuck").await;
    rig.attach("used-open").await;
    rig.save().await;
    rig.core.note_stuck("used-open");
    let error = rig.send("used-open").await.unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::SessionStuck);
    never_sent(&rig.methods("used-open"), "session/stop");
    never_sent(&rig.methods("used-open"), "turn/start");
    rig.finish().await;
}
