//! A refresh that is running when another save lands, and refreshes that fail: the chat keeps its older number, so
//! its next message refreshes again, and nothing is sent in between.
use super::{Rig, S5, never_sent, sent_before};

#[tokio::test]
async fn a_second_save_during_the_stop_is_part_of_the_reopen() {
    let rig = Rig::new("t10-stop").await;
    rig.attach("used-open").await;
    rig.save().await;
    rig.hold("session/stop");
    let sending = rig.send_task("turn/start", "used-open");
    rig.reached("session/stop").await;
    rig.save().await;
    rig.release("session/stop");
    sending.await.unwrap().unwrap();
    sent_before(&rig.methods("used-open"), "session/stop", "turn/start");
    assert_eq!(
        rig.count("session/stop", "used-open"),
        1,
        "the reopen after the stop reads the files after the second save"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_second_save_during_the_reopen_for_saved_loops_switches_the_chat_again() {
    let rig = Rig::new("t10-loop-reopen").await;
    rig.flag("loops-used-loop");
    rig.attach("used-loop").await;
    rig.save().await;
    // The next resume is the refresh's own reopen for the chat's loops.
    rig.hold("session/resume");
    let sending = rig.send_task("turn/start", "used-loop");
    rig.reached("session/resume").await;
    rig.save().await;
    rig.release("session/resume");
    sending.await.unwrap().unwrap();
    let methods = rig.methods("used-loop");
    sent_before(&methods, "session/stop", "turn/start");
    assert_eq!(rig.count("session/stop", "used-loop"), 2, "{methods:?}");
    rig.finish().await;
}

async fn failing_step(flag: &str, name: &str) {
    let rig = Rig::new(name).await;
    rig.attach("used-open").await;
    rig.save().await;
    rig.flag(flag);
    let error = rig
        .send("used-open")
        .await
        .err()
        .unwrap_or_else(|| panic!("send must fail"));
    assert_ne!(
        error.server_code.as_deref(),
        Some("instructionsNotApplied"),
        "a failing Vibe stays the real error: {error:?}"
    );
    assert_ne!(error.message, S5);
    never_sent(&rig.methods("used-open"), "turn/start");
    rig.unflag(flag);
    rig.send("used-open")
        .await
        .unwrap_or_else(|error| panic!("send after failed refresh: {error:?}"));
    let methods = rig.methods("used-open");
    sent_before(&methods, "session/stop", "turn/start");
    assert_eq!(
        rig.count("session/stop", "used-open"),
        2,
        "the failed switch kept the older number, so the next message switched again: {methods:?}"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_failed_stop_keeps_the_old_number() {
    failing_step("reject-session-stop", "t10-stop-failed").await;
}

#[tokio::test]
async fn a_stop_without_closed_true_keeps_the_old_number() {
    failing_step("stop-open", "t10-stop-open").await;
}

#[tokio::test]
async fn a_failed_reload_of_a_never_used_chat_keeps_the_old_number() {
    let rig = Rig::new("t10-reload-failed").await;
    let (core, cwd) = (rig.core.clone(), rig.root.clone());
    core.session_call(
        crate::Origin::Ui,
        "session/start",
        serde_json::json!({"agentConfig":{"cwd":cwd}}),
    )
    .await
    .unwrap();
    rig.save().await;
    rig.flag("reject-config-reload");
    let error = rig.send("new1").await.unwrap_err();
    assert_ne!(error.server_code.as_deref(), Some("instructionsNotApplied"));
    never_sent(&rig.methods("new1"), "turn/start");
    rig.unflag("reject-config-reload");
    rig.send("new1").await.unwrap();
    let methods = rig.methods("new1");
    sent_before(&methods, "config/reload", "turn/start");
    assert_eq!(rig.count("config/reload", "new1"), 2, "{methods:?}");
    never_sent(&methods, "session/stop");
    rig.finish().await;
}
