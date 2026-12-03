//! A held queue edit can release a new turn after a permissions switch.
use super::*;

const START: &str = "session/turn/queue/edit/start";
const SAVE: &str = "session/turn/queue/edit/save";
const CANCEL: &str = "session/turn/queue/edit/cancel";
const ABANDON: &str = "session/turn/queue/edit/abandon";

async fn call(core: &Core, method: &str) -> Result<crate::CommandResult, crate::CoreError> {
    let mut params = json!({"sessionId":"chat","queueItemId":"q1","editId":"e1"});
    if method == SAVE {
        params["idempotencyKey"] = json!("save-1");
        params["entries"] = json!([{"role":"user","content":[{"type":"text","text":"new draft"}]}]);
    }
    core.execute(
        Origin::Ui,
        Command::Call {
            method: method.into(),
            params,
            confirmation_token: None,
        },
    )
    .await
}

async fn held_queue(name: &str) -> (Core, Calls) {
    let core = start_with_keys(name, None, true, ENABLED_ROW).await;
    let calls: Calls = Arc::default();
    chat(&core, "chat", 1, true, true, &calls, ok);
    call(&core, START).await.unwrap();
    let held = core.shared.plugin_refresh.lock("chat").await;
    switch(&core, false).await;
    assert!(config_disabled(&core));
    // The previous turn ended, but the edited, unpaused head is still queued.
    let _ = core.shared.store.load(
        json!({
            "session":{"id":"chat","cwd":core.shared.default_cwd,"status":{"type":"idle"}},
            "entries":[], "turns":[{"id":"t1"}],
            "turnQueue":{"paused":false,"items":[{"id":"q1"}]}
        }),
        vw_session::LoadKind::New,
    );
    assert!(crate::recovery::working(&core.shared, "chat"));
    assert!(core.shared.channels.switch_stale("chat"));
    drop(held);
    (core, calls)
}

#[tokio::test]
async fn edit_save_after_off_does_not_release_old_runtime() {
    let (core, calls) = held_queue("edit-save-stale").await;
    let result = call(&core, SAVE).await;
    assert_eq!(
        count(&calls, Some("chat"), SAVE),
        0,
        "save reached stale chat: {result:?}"
    );
    assert_eq!(
        result.unwrap_err().server_code.as_deref(),
        Some("developerSwitchNotApplied")
    );
    assert_eq!(
        core.shared.queue_edits.edit_id("chat", "q1").as_deref(),
        Some("e1")
    );
    // A route save's error handler tries to cancel: it must not release the original item to run.
    let release = call(&core, CANCEL).await;
    assert_eq!(
        release.unwrap_err().server_code.as_deref(),
        Some("developerSwitchNotApplied")
    );
    assert_eq!(count(&calls, Some("chat"), CANCEL), 0);
    assert_eq!(count(&calls, Some("chat"), ABANDON), 1);
    core.shutdown().await;
}

#[tokio::test]
async fn edit_cancel_after_off_abandons_without_draining() {
    let (core, calls) = held_queue("edit-cancel-stale").await;
    let result = call(&core, CANCEL).await;
    assert_eq!(
        count(&calls, Some("chat"), CANCEL),
        0,
        "cancel reached stale chat: {result:?}"
    );
    assert_eq!(
        result.unwrap_err().server_code.as_deref(),
        Some("developerSwitchNotApplied")
    );
    assert_eq!(count(&calls, Some("chat"), ABANDON), 1);
    core.shutdown().await;
}

#[tokio::test]
async fn edit_shutdown_after_off_abandons_without_draining() {
    let (core, calls) = held_queue("edit-shutdown-stale").await;
    core.shutdown().await;
    assert_eq!(count(&calls, Some("chat"), CANCEL), 0);
    assert_eq!(count(&calls, Some("chat"), ABANDON), 1);
}

#[tokio::test]
async fn edit_save_and_cancel_still_work_with_current_settings() {
    for method in [SAVE, CANCEL] {
        let core =
            start_with_keys(&format!("edit-current-{method}"), None, true, ENABLED_ROW).await;
        let calls: Calls = Arc::default();
        chat(&core, "chat", 1, true, true, &calls, ok);
        call(&core, START).await.unwrap();
        call(&core, method).await.unwrap();
        assert_eq!(count(&calls, Some("chat"), method), 1);
        assert_eq!(count(&calls, Some("chat"), ABANDON), 0);
        core.shutdown().await;
    }
}
