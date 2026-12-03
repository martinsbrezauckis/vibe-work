//! Ordinary chats keep working after a save: a chat that was only viewed, closed while idle, reopened, restarted with
//! the app, new, forked or imported is never refused. Each one either opens with the new instructions at once or is
//! switched once, then its message goes out.
use serde_json::json;

use super::{Rig, never_sent, sent_before};
use crate::Origin;

#[tokio::test]
async fn an_ambiguous_turnless_chat_is_neither_reloaded_nor_stopped_after_a_save() {
    let rig = Rig::new("ambiguous-turnless").await;
    rig.attach("fresh-unknown").await;
    rig.save().await;
    super::refused(rig.send("fresh-unknown").await, super::S5);
    let methods = rig.methods("fresh-unknown");
    never_sent(&methods, "config/reload");
    never_sent(&methods, "session/stop");
    never_sent(&methods, "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_that_was_only_viewed_opens_with_the_new_instructions_and_is_not_stopped() {
    let rig = Rig::new("ordinary-viewed").await;
    rig.core
        .view_session(Origin::Ui, Some("used-viewed".to_owned()))
        .await
        .unwrap();
    assert!(!rig.core.shared.channels.has_channel("used-viewed"));
    rig.save().await;
    rig.send("used-viewed").await.unwrap();
    let methods = rig.methods("used-viewed");
    never_sent(&methods, "session/stop");
    assert_eq!(rig.count("session/resume", "used-viewed"), 1);
    assert_eq!(rig.count("turn/start", "used-viewed"), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_closed_while_idle_is_switched_once_and_then_sent() {
    let rig = Rig::new("ordinary-idle-closed").await;
    rig.attach("used-idle").await;
    assert!(rig.core.shared.channels.close("used-idle").await);
    rig.save().await;
    rig.send("used-idle").await.unwrap();
    let methods = rig.methods("used-idle");
    sent_before(&methods, "session/stop", "turn/start");
    assert_eq!(rig.count("session/stop", "used-idle"), 1, "{methods:?}");
    // The switch is done: a second message needs nothing more.
    rig.send("used-idle").await.unwrap();
    assert_eq!(rig.count("session/stop", "used-idle"), 1);
    assert_eq!(rig.count("turn/start", "used-idle"), 2);
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_reopened_after_a_switch_is_not_refused_or_switched_again() {
    let rig = Rig::new("ordinary-reopened").await;
    rig.attach("used-open").await;
    rig.save().await;
    rig.send("used-open").await.unwrap();
    assert!(rig.core.shared.channels.close("used-open").await);
    // Closed while idle with no save since: reopening it is an ordinary open.
    rig.send("used-open").await.unwrap();
    assert_eq!(rig.count("session/stop", "used-open"), 1);
    assert_eq!(rig.count("turn/start", "used-open"), 2);
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_after_an_app_restart_opens_on_the_new_process_without_a_stop() {
    let rig = Rig::new("ordinary-restart").await;
    rig.attach("used-open").await;
    let before = rig.core.status().server.pid;
    assert!(rig.core.shared.supervisor.kill_now());
    until_restarted(&rig, before).await;
    rig.save().await;
    rig.send("used-open").await.unwrap();
    never_sent(&rig.methods("used-open"), "session/stop");
    assert_eq!(rig.count("turn/start", "used-open"), 1);
    rig.finish().await;
}

async fn until_restarted(rig: &Rig, before: Option<u32>) {
    super::until("the server was replaced", || {
        rig.core
            .status()
            .server
            .pid
            .is_some_and(|pid| Some(pid) != before)
    })
    .await;
}

#[tokio::test]
async fn a_new_chat_started_after_a_save_needs_no_switch() {
    let rig = Rig::new("ordinary-new").await;
    rig.save().await;
    let (core, cwd) = (rig.core.clone(), rig.root.clone());
    core.session_call(
        Origin::Ui,
        "session/start",
        json!({"agentConfig":{"cwd":cwd}}),
    )
    .await
    .unwrap();
    rig.send("new1").await.unwrap();
    let methods = rig.methods("new1");
    never_sent(&methods, "session/stop");
    never_sent(&methods, "config/reload");
    assert_eq!(rig.count("turn/start", "new1"), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_fork_made_after_a_save_needs_no_switch() {
    let rig = Rig::new("ordinary-fork").await;
    rig.save().await;
    rig.attach("used-src").await;
    rig.core
        .forward(
            Origin::Ui,
            "session/fork",
            json!({"sourceSessionId":"used-src"}),
            None,
        )
        .await
        .unwrap();
    rig.send("used-fork-of-used-src").await.unwrap();
    let methods = rig.methods("used-fork-of-used-src");
    never_sent(&methods, "session/stop");
    assert_eq!(rig.count("turn/start", "used-fork-of-used-src"), 1);
    rig.finish().await;
}

#[tokio::test]
async fn an_imported_chat_opened_after_a_save_needs_no_switch() {
    let rig = Rig::new("ordinary-import").await;
    rig.save().await;
    rig.attach("import").await;
    rig.send("used-imported").await.unwrap();
    let methods = rig.methods("used-imported");
    never_sent(&methods, "session/stop");
    assert_eq!(rig.count("turn/start", "used-imported"), 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_with_no_save_at_all_is_never_stopped() {
    let rig = Rig::new("ordinary-no-save").await;
    rig.attach("used-open").await;
    rig.send("used-open").await.unwrap();
    never_sent(&rig.methods("used-open"), "session/stop");
    rig.finish().await;
}

#[tokio::test]
async fn a_lease_inventory_that_still_shows_the_apps_own_server_does_not_change_the_result() {
    // Vibe publishes a chat's lease two seconds late: right after the app closed the chat, the inventory can still name
    // the app's own server as its holder. The number rule never reads it, so the chat is switched once and sent.
    let rig = Rig::new("ordinary-own-lease").await;
    rig.attach("used-idle").await;
    assert!(rig.core.shared.channels.close("used-idle").await);
    rig.flag("lease-own-used-idle");
    rig.save().await;
    rig.send("used-idle").await.unwrap();
    let methods = rig.methods("used-idle");
    sent_before(&methods, "session/stop", "turn/start");
    rig.expect_count("session/stop", "used-idle", 1);
    rig.unflag("lease-own-used-idle");
    // And an empty inventory, as after a failed first read, changes nothing either.
    assert!(rig.core.shared.channels.close("used-idle").await);
    rig.send("used-idle").await.unwrap();
    rig.expect_count("session/stop", "used-idle", 1);
    rig.expect_count("turn/start", "used-idle", 2);
    rig.finish().await;
}
