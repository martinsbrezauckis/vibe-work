//! Why a chat with older instructions is refused, in the exact sentences, with the real errors left alone; and what
//! the settings screen's Apply reports about the chats it could not switch.
use serde_json::json;

use super::{Rig, S1, S2, S3, S5, never_sent, refused, sent_before};
use crate::instructions_view::InstructionsResult;
use crate::{CommandResult, Origin};

async fn refusal(chat: &str, sentence: &str, name: &str) {
    let rig = Rig::new(name).await;
    rig.attach(chat).await;
    rig.save().await;
    refused(rig.send(chat).await, sentence);
    let methods = rig.methods(chat);
    never_sent(&methods, "turn/start");
    never_sent(&methods, "session/stop");
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_that_is_working_says_so() {
    refusal("busy-open", S1, "s1-working").await;
}

#[tokio::test]
async fn a_queue_that_is_not_paused_counts_as_working() {
    refusal("queued-open", S1, "s1-queue").await;
}

#[tokio::test]
async fn a_background_process_is_named_when_nothing_else_is_active() {
    refusal("proc-open", S2, "s2-process").await;
}

#[tokio::test]
async fn a_paused_queue_with_a_message_is_named_when_nothing_else_applies() {
    refusal("paused-open", S3, "s3-queue").await;
}

#[tokio::test]
async fn the_reasons_are_chosen_in_the_order_working_process_queue() {
    refusal("busy-proc-open", S1, "order-working-process").await;
    refusal("busy-paused-open", S1, "order-working-queue").await;
    refusal("paused-proc-open", S2, "order-process-queue").await;
}

#[tokio::test]
async fn a_chat_with_no_loaded_view_says_it_could_not_reopen_yet() {
    let rig = Rig::new("s5-no-view").await;
    rig.attach("used-open").await;
    rig.save().await;
    let _ = rig.core.shared.store.remove("used-open");
    refused(rig.send("used-open").await, S5);
    never_sent(&rig.methods("used-open"), "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn the_debug_api_gets_the_same_sentence_as_the_window() {
    let rig = Rig::new("same-text").await;
    rig.attach("proc-open").await;
    rig.save().await;
    let params = super::rig::params("turn/start", "proc-open");
    let error = rig
        .core
        .forward(Origin::DebugApi, "turn/start", params, None)
        .await
        .expect_err("refused");
    assert_eq!(error.message, S2);
    assert_eq!(error.server_code.as_deref(), Some("instructionsNotApplied"));
    rig.finish().await;
}

#[tokio::test]
async fn a_paused_queue_blocks_new_work_until_its_message_is_removed() {
    let rig = Rig::new("t12-paused").await;
    rig.attach("paused-open").await;
    rig.save().await;
    for method in [
        "session/turn/queue/resume",
        "loops/create",
        "session/compact",
    ] {
        refused(rig.send_with(method, "paused-open").await, S3);
        never_sent(&rig.methods("paused-open"), method);
    }
    // The message is removed; Vibe's next state of the chat shows an empty queue.
    rig.flag("queue-empty-paused-open");
    rig.core
        .forward(
            Origin::Ui,
            "session/read",
            json!({"sessionId":"paused-open"}),
            None,
        )
        .await
        .unwrap();
    rig.send_with("session/turn/queue/resume", "paused-open")
        .await
        .unwrap();
    sent_before(
        &rig.methods("paused-open"),
        "session/stop",
        "session/turn/queue/resume",
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_refusal_before_the_first_message_of_a_new_chat_does_not_lose_the_chat() {
    let rig = Rig::new("unstarted-kept").await;
    let (core, cwd) = (rig.core.clone(), rig.root.clone());
    core.session_call(
        Origin::Ui,
        "session/start",
        json!({"agentConfig":{"cwd":cwd}}),
    )
    .await
    .unwrap();
    rig.hold("runtime/read");
    let sending = rig.send_task("turn/start", "new1");
    rig.reached("runtime/read").await;
    rig.save().await;
    rig.release("runtime/read");
    refused(sending.await.unwrap(), super::S4);
    assert!(
        rig.core
            .shared
            .plugin_refresh
            .unstarted(&rig.core.shared, "new1"),
        "nothing was sent, so the chat has not started"
    );
    rig.send("new1").await.unwrap();
    let methods = rig.methods("new1");
    sent_before(&methods, "config/reload", "turn/start");
    never_sent(&methods, "session/stop");
    rig.finish().await;
}

fn applied(result: &CommandResult) -> (u32, u32) {
    let CommandResult::Instructions {
        result: InstructionsResult::Applied { reopened, waiting },
    } = result
    else {
        panic!("Apply reports what it did")
    };
    (*reopened, *waiting)
}

#[tokio::test]
async fn apply_counts_the_open_chats_it_switched_and_the_ones_still_waiting() {
    let rig = Rig::new("n-counts").await;
    assert_eq!(applied(&rig.save_and_apply().await.unwrap()), (0, 0));
    rig.attach("used-open").await;
    rig.attach("busy-one").await;
    rig.attach("busy-two").await;
    assert_eq!(applied(&rig.save_and_apply().await.unwrap()), (1, 2));
    rig.finish().await;
}

#[tokio::test]
async fn apply_fails_when_a_chat_cannot_be_switched_and_the_save_is_kept() {
    let rig = Rig::new("n-fails").await;
    rig.attach("used-open").await;
    rig.flag("reject-session-stop");
    let error = rig
        .save_and_apply()
        .await
        .expect_err("a failing switch is reported");
    assert_ne!(error.server_code.as_deref(), Some("instructionsNotApplied"));
    // The file was saved: the next message switches the chat.
    rig.unflag("reject-session-stop");
    rig.send("used-open").await.unwrap();
    sent_before(&rig.methods("used-open"), "session/stop", "turn/start");
    rig.finish().await;
}
