//! A save lands while the app waits for Vibe: during a held start, fork, import, continue or resume reply, between the
//! last check and the send, and while a resume that timed out is retried. In each case the next message goes out only
//! after the chat has switched, or nothing is sent and the person is told to try again.
use serde_json::json;

use super::{Rig, S4, never_sent, refused, sent_before, until};
use crate::{ErrorCode, Origin};

#[tokio::test]
async fn a_save_while_the_outbound_permit_is_held_sends_no_stale_frame() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let rig = Rig::new("outbound-permit").await;
    let id = "used-open";
    rig.attach(id).await;
    rig.hold("session/read");
    let core = rig.core.clone();
    let held = tokio::spawn(async move {
        core.shared
            .gate
            .call("session/read", json!({"sessionId":id}), None)
            .await
    });
    rig.reached("session/read").await;
    let params = super::rig::params("turn/start", id);
    let mut send = Box::pin(crate::turn_start::call(
        &rig.core.shared,
        "turn/start",
        &params,
        None,
        None,
    ));
    poll_fn(|cx| {
        assert!(
            matches!(send.as_mut().poll(cx), Poll::Pending),
            "the request must wait for the occupied channel permit"
        );
        Poll::Ready(())
    })
    .await;
    rig.save().await;
    rig.release("session/read");
    held.await.unwrap().unwrap();
    let result = send
        .await
        .map_err(|error| crate::CoreError::from_gate("turn/start", &error));
    refused(result, S4);
    never_sent(&rig.methods(id), "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_save_during_a_held_start_reply_reloads_the_new_chat_before_its_first_message() {
    let rig = Rig::new("t1-start").await;
    rig.hold("session/start");
    let (core, cwd) = (rig.core.clone(), rig.root.clone());
    let starting = tokio::spawn(async move {
        core.session_call(
            Origin::Ui,
            "session/start",
            json!({"agentConfig":{"cwd":cwd}}),
        )
        .await
    });
    rig.reached("session/start").await;
    rig.save().await;
    rig.release("session/start");
    starting.await.unwrap().unwrap();
    rig.send("new1").await.unwrap();
    let methods = rig.methods("new1");
    sent_before(&methods, "config/reload", "turn/start");
    never_sent(&methods, "session/stop");
    rig.finish().await;
}

async fn fork_case(attach: bool) {
    let rig = Rig::new(if attach { "t2-attach" } else { "t2-detached" }).await;
    rig.attach("used-src").await;
    rig.hold("session/fork");
    let core = rig.core.clone();
    let forking = tokio::spawn(async move {
        core.forward(
            Origin::Ui,
            "session/fork",
            json!({"sourceSessionId":"used-src","attach":attach}),
            None,
        )
        .await
    });
    rig.reached("session/fork").await;
    rig.save().await;
    rig.release("session/fork");
    forking
        .await
        .unwrap_or_else(|error| panic!("fork task: {error}"))
        .unwrap_or_else(|error| panic!("fork: {error:?}"));
    let fork = "used-fork-of-used-src";
    rig.send(fork)
        .await
        .unwrap_or_else(|error| panic!("send fork: {error:?}"));
    sent_before(&rig.methods(fork), "session/stop", "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_fork_with_no_turns_in_its_reply_still_switches_before_work() {
    let rig = Rig::new("fork-empty-turns").await;
    rig.attach("used-src").await;
    let fork = "used-fork-of-used-src";
    rig.flag(&format!("empty-turns-{fork}"));
    rig.core
        .forward(
            Origin::Ui,
            "session/fork",
            json!({"sourceSessionId":"used-src"}),
            None,
        )
        .await
        .unwrap();
    rig.save().await;
    rig.send(fork).await.unwrap();
    let methods = rig.methods(fork);
    sent_before(&methods, "session/stop", "turn/start");
    never_sent(&methods, "config/reload");
    rig.finish().await;
}

#[tokio::test]
async fn a_detached_fork_with_no_turns_in_its_reply_still_switches_before_work() {
    let rig = Rig::new("detached-fork-empty-turns").await;
    rig.attach("used-src").await;
    let fork = "used-fork-of-used-src";
    rig.flag(&format!("empty-turns-{fork}"));
    rig.core
        .forward(
            Origin::Ui,
            "session/fork",
            json!({"sourceSessionId":"used-src", "attach":false}),
            None,
        )
        .await
        .unwrap();
    rig.save().await;
    rig.send(fork).await.unwrap();
    let methods = rig.methods(fork);
    sent_before(&methods, "session/stop", "turn/start");
    never_sent(&methods, "config/reload");
    rig.finish().await;
}

#[tokio::test]
async fn an_owned_child_with_a_parent_is_not_stopped_to_refresh_instructions() {
    let rig = Rig::new("owned-child-empty-turns").await;
    rig.flag("owns-used-src");
    rig.attach("used-src").await;
    let child = "used-fork-of-used-src";
    rig.flag(&format!("empty-turns-{child}"));
    rig.core
        .forward(
            Origin::Ui,
            "session/fork",
            json!({"sourceSessionId":"used-src"}),
            None,
        )
        .await
        .unwrap();
    rig.save().await;
    let error = rig.send(child).await.unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::Denied);
    let methods = rig.methods(child);
    never_sent(&methods, "session/stop");
    never_sent(&methods, "config/reload");
    never_sent(&methods, "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_save_during_a_held_attaching_fork_reply_refreshes_the_new_chat() {
    fork_case(true).await;
}

#[tokio::test]
async fn a_save_during_a_held_detached_fork_reply_refreshes_the_new_chat() {
    fork_case(false).await;
}

#[tokio::test]
async fn a_save_during_an_import_makes_the_returned_chat_refresh_before_its_message() {
    let rig = Rig::new("t3-import").await;
    rig.hold("session/resume");
    let core = rig.core.clone();
    let opening = tokio::spawn(async move { core.attach_session(Origin::Ui, "import").await });
    rig.reached("session/resume").await;
    rig.save().await;
    rig.release("session/resume");
    opening.await.unwrap().unwrap();
    assert_eq!(
        rig.core.shared.channels.canonical("import"),
        "used-imported"
    );
    rig.send("used-imported").await.unwrap();
    sent_before(&rig.methods("used-imported"), "session/stop", "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_save_during_a_held_continue_reply_refreshes_the_continued_chat() {
    let rig = Rig::new("t3-continue").await;
    rig.hold("session/continue");
    let core = rig.core.clone();
    let cwd = rig.root.clone();
    let mut continuing = tokio::spawn(async move {
        core.forward(
            Origin::Ui,
            "session/continue",
            json!({"agentConfig":{"cwd":cwd}}),
            None,
        )
        .await
    });
    tokio::select! {
        () = rig.reached("session/continue") => {}
        result = &mut continuing => panic!("continue ended before it was held: {result:?}"),
    }
    rig.save().await;
    rig.release("session/continue");
    continuing.await.unwrap().unwrap();
    rig.send("used-continued").await.unwrap();
    sent_before(&rig.methods("used-continued"), "session/stop", "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_save_during_the_first_resume_of_an_unlisted_chat_refuses_the_send_and_the_next_one_refreshes()
 {
    let rig = Rig::new("t4-first-resume").await;
    rig.hold("session/resume");
    let sending = rig.send_task("turn/start", "used-open");
    rig.reached("session/resume").await;
    rig.save().await;
    rig.release("session/resume");
    refused(sending.await.unwrap(), S4);
    never_sent(&rig.methods("used-open"), "turn/start");
    rig.send("used-open").await.unwrap();
    sent_before(&rig.methods("used-open"), "session/stop", "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_save_after_the_check_and_before_the_send_sends_nothing() {
    let rig = Rig::new("t5-before-send").await;
    rig.attach("used-open").await;
    // The model check of the chat runs after the instruction check and before the send.
    rig.hold("runtime/read");
    let sending = rig.send_task("turn/start", "used-open");
    rig.reached("runtime/read").await;
    rig.save().await;
    rig.release("runtime/read");
    refused(sending.await.unwrap(), S4);
    assert_eq!(rig.count("turn/start", "used-open"), 0);
    rig.send("used-open").await.unwrap();
    sent_before(&rig.methods("used-open"), "session/stop", "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_save_during_the_retry_wait_sends_no_second_attempt() {
    let rig = Rig::new("t5-retry-wait").await;
    rig.attach("used-open").await;
    // The first attempt is answered with a refusal for a finished turn, which the app retries once released.
    rig.flag("conflict-once");
    rig.hold("turn/start");
    let sending = rig.send_task("turn/start", "used-open");
    rig.reached("turn/start").await;
    rig.save().await;
    rig.release("turn/start");
    refused(sending.await.unwrap(), S4);
    assert_eq!(
        rig.count("turn/start", "used-open"),
        1,
        "only the first attempt left the app"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_failed_open_leaves_the_number_of_a_chat_that_was_not_loaded_at_the_save() {
    let rig = Rig::new("t6-failed-open").await;
    let before = rig.core.status().server.pid;
    // The open fails after Vibe answered the resume: it may hold a loaded copy the app never bound.
    rig.flag("reject-session-approvalPolicy-update");
    rig.attach_result("used-open").await.unwrap_err();
    assert_eq!(rig.core.status().server.pid, before, "the process lives on");
    // The chat is not loaded, so the settings screen's Apply never listed it.
    rig.save().await;
    rig.unflag("reject-session-approvalPolicy-update");
    rig.send("used-open").await.unwrap();
    sent_before(&rig.methods("used-open"), "session/stop", "turn/start");
    rig.expect_count("session/stop", "used-open", 1);
    rig.finish().await;
}

#[tokio::test]
async fn an_open_that_times_out_ends_the_process_and_the_next_open_needs_no_stop() {
    let rig = Rig::new("t6-timeout").await;
    let before = rig.core.status().server.pid;
    // Vibe answers the resume and the check that follows it never answers: the app cannot tell what the process holds.
    rig.hold("session/approvalPolicy/update");
    let error = rig.send("used-open").await.unwrap_err();
    assert_eq!(error.code, ErrorCode::SessionStuck);
    assert!(!rig.core.shared.channels.has_channel("used-open"));
    // Closing a channel with an unanswered request ends the whole Vibe process (rpc `close`), so no copy survives.
    until("the Vibe process was replaced", || {
        rig.core
            .status()
            .server
            .pid
            .is_some_and(|pid| Some(pid) != before)
    })
    .await;
    // The chat was not loaded for the settings screen's Apply, so Apply never listed it.
    rig.save().await;
    rig.release("session/approvalPolicy/update");
    rig.core
        .retry_reopen(Origin::Ui, "used-open")
        .await
        .unwrap();
    // The new process cannot hold an older copy: the open took the newest number, and the message goes out at once.
    rig.send("used-open").await.unwrap();
    rig.expect_count("session/stop", "used-open", 0);
    rig.expect_count("turn/start", "used-open", 1);
    rig.finish().await;
}

#[tokio::test]
async fn opening_a_chat_with_older_instructions_starts_its_switch_without_a_message() {
    let rig = Rig::new("t11-try-again").await;
    rig.attach("used-open").await;
    assert!(rig.core.shared.channels.close("used-open").await);
    rig.save().await;
    // Try again, a saved loop or a new chat only opens the chat; no message follows, and nothing waits for the
    // five-minute idle time.
    rig.attach("used-open").await;
    until("the opened chat is switched", || {
        rig.count("session/stop", "used-open") == 1
    })
    .await;
    never_sent(&rig.methods("used-open"), "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_stale_chat_with_a_saved_loop_is_switched_by_the_idle_check() {
    let rig = Rig::new("t11-loop").await;
    rig.flag("loops-used-loop");
    rig.attach("used-loop").await;
    rig.save().await;
    // The pump runs this check every few seconds; the chat has loops and is open and unviewed but not idle for 300 s.
    crate::recovery::close_idle(&rig.core.shared);
    until("the idle check switched the chat", || {
        rig.count("session/stop", "used-loop") == 1 && rig.count("session/resume", "used-loop") == 2
    })
    .await;
    rig.finish().await;
}
