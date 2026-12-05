//! Pinned scheduler and writer-queued barriers for controlled recovery after unlock.
//! Uses the local model endpoint and disposable Vibe home from the parent runtime fixture.
use super::*;

pub(super) async fn fixture(
    tag: &str,
) -> (
    LocalModelApi,
    tempfile::TempDir,
    PathBuf,
    Arc<vw_keys::KeyService>,
    crate::Core,
) {
    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join(tag);
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    glm_config(root.path(), true, "accept-edits");
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    (api, root, work, keys, core)
}

async fn finished_chat(core: &crate::Core, work: &Path) -> String {
    let chat = new_chat(core, work, "accept-edits").await;
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            model_name: None,
            model_display_name: None,
            session_id: chat.clone(),
            model_alias: Some("mistral-large-4-0".into()),
            reasoning_effort: None,
        },
    )
    .await
    .unwrap();
    send(core, &chat, "Finish before the unlock.").await;
    wait_completed(core, &chat).await;
    chat
}

#[tokio::test]
async fn live_loop_fires_inside_hold_and_recovery_retries_after_clear() {
    use tokio::sync::oneshot;

    let (api, _root, work, keys, core) = fixture("loop-fire").await;
    let chat = finished_chat(&core, &work).await;
    let created = call(
        &core,
        "loops/create",
        json!({
            "sessionId":chat,"interval":"30s","prompt":"Scheduled check."
        }),
    )
    .await;
    assert!(created["loop"]["nextFireAt"].is_number(), "{created}");
    let prior_requests = api.requests.lock().unwrap().len();
    keys.lock();

    let (entered, reached) = oneshot::channel();
    let (resume, continue_unlock) = oneshot::channel();
    crate::default_recovery::barrier::install(
        &core.shared,
        crate::default_recovery::barrier::Hook {
            entered,
            resume: continue_unlock,
        },
    );
    let unlocking = core.clone();
    let unlock_task = tokio::spawn(async move {
        unlocking
            .execute(
                crate::Origin::Ui,
                crate::Command::Keys {
                    request: crate::KeyRequest::UnlockVault {
                        passphrase: crate::SecretInput::new("unlockpick test password"),
                        vault: None,
                        unlock_method: None,
                    },
                },
            )
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(20), reached)
        .await
        .unwrap()
        .unwrap();
    assert!(
        core.shared.supervisor.current().is_none(),
        "the old server is held"
    );
    tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            if api.requests.lock().unwrap().len() > prior_requests {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the pinned scheduler fired during the hold");
    resume.send(()).unwrap();
    let result = unlock_task.await.unwrap();
    assert!(
        serde_json::to_value(&result)
            .unwrap()
            .to_string()
            .contains("saved default model"),
        "{result:?}"
    );
    wait_completed(&core, &chat).await;
    assert_eq!(
        generation(&core),
        Some(1),
        "the loop run was not cut by a restart"
    );

    let cleared = call(&core, "loops/clear", json!({"sessionId":chat})).await;
    assert_eq!(cleared["count"], 1, "{cleared}");
    tokio::time::timeout(Duration::from_secs(30), async {
        while generation(&core) != Some(2) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("deferred recovery restarted after the loop was removed");
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn unanswered_live_loop_inventory_defers_and_retries() {
    let (api, _root, work, keys, core) = fixture("inventory-timeout").await;
    let chat = finished_chat(&core, &work).await;
    assert!(core.shared.channels.has_channel(&chat));
    keys.lock();
    crate::default_recovery::barrier::pause_inventory_once(&core.shared);
    let result = core
        .execute(
            crate::Origin::Ui,
            crate::Command::Keys {
                request: crate::KeyRequest::UnlockVault {
                    passphrase: crate::SecretInput::new("unlockpick test password"),
                    vault: None,
                    unlock_method: None,
                },
            },
        )
        .await
        .unwrap();
    assert!(
        serde_json::to_value(&result)
            .unwrap()
            .to_string()
            .contains("saved default model"),
        "{result:?}"
    );
    assert_eq!(
        generation(&core),
        Some(1),
        "an unanswered inventory keeps the old server"
    );
    // The production retry budget is ten minutes. Allow several five-second retry intervals
    // when other real-server tests share a loaded host; the eventual generation is the proof.
    tokio::time::timeout(Duration::from_secs(60), async {
        while generation(&core) != Some(2) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("a later answered inventory permits one restart");
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn admission_timeout_tells_the_person_and_retries_after_the_command_drains() {
    let (api, _root, work, keys, core) = fixture("admission-timeout").await;
    let _chat = finished_chat(&core, &work).await;
    keys.lock();
    let admitted_command = core.shared.supervisor.admission().await;
    let result = core
        .execute(
            crate::Origin::Ui,
            crate::Command::Keys {
                request: crate::KeyRequest::UnlockVault {
                    passphrase: crate::SecretInput::new("unlockpick test password"),
                    vault: None,
                    unlock_method: None,
                },
            },
        )
        .await
        .unwrap();
    assert!(
        serde_json::to_value(&result)
            .unwrap()
            .to_string()
            .contains(
                "Vibe Work could not confirm your saved default model yet. Choose a model in each new chat. Vibe Work will retry when chats are quiet for up to 10 minutes."
            ),
        "{result:?}"
    );
    assert_eq!(generation(&core), Some(1));
    drop(admitted_command);
    tokio::time::timeout(Duration::from_secs(20), async {
        while generation(&core) != Some(2) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("deferred recovery restarts after admission drains");
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn a_command_waiting_behind_a_long_relaunch_gets_a_plain_retry_result() {
    let (api, _root, _work, _keys, core) = fixture("command-wait").await;
    let hold = core
        .shared
        .supervisor
        .hold_restart()
        .await
        .expect("ready server");
    let result = tokio::time::timeout(
        Duration::from_secs(65),
        core.execute(
            crate::Origin::Ui,
            crate::Command::Call {
                method: "config/read".into(),
                params: json!({}),
                confirmation_token: None,
            },
        ),
    )
    .await
    .expect("a waiting command has a 60-second admission limit");
    let error = result.expect_err("the held command was not sent");
    assert_eq!(error.code, crate::ErrorCode::ServerUnavailable);
    assert_eq!(
        error.message,
        "Vibe Work is still restarting. Try again. Nothing was sent."
    );
    drop(hold);
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn refresh_worker_does_not_wait_behind_a_writer_queued_after_its_parent() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    use tokio::sync::oneshot;

    let (api, _root, work, _keys, core) = fixture("writer-queued").await;
    let chat = finished_chat(&core, &work).await;
    let (entered, reached) = oneshot::channel();
    let (resume, continue_worker) = oneshot::channel();
    crate::plugin_refresh::barrier::install(
        &core.shared,
        crate::plugin_refresh::barrier::Hook {
            entered,
            resume: continue_worker,
        },
    );
    let refreshing = core.clone();
    let refresh_task = tokio::spawn(async move {
        refreshing
            .execute(
                crate::Origin::Ui,
                crate::Command::RefreshPlugins { session_id: chat },
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(15), reached)
        .await
        .unwrap()
        .unwrap();
    let temporary_reader = core.shared.supervisor.admission().await;
    let writer = core.shared.supervisor.hold_restart();
    tokio::pin!(writer);
    assert!(matches!(
        writer
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    resume.send(()).unwrap();
    drop(temporary_reader);
    let hold = tokio::time::timeout(Duration::from_secs(3), writer)
        .await
        .expect("a queued writer must acquire before the refresh worker asks for a read")
        .expect("ready server");
    drop(hold);
    tokio::time::timeout(Duration::from_secs(15), refresh_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn background_reopen_keeps_its_pending_work_while_restart_is_held() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let (api, _root, work, _keys, core) = fixture("background-reopen").await;
    let chat = finished_chat(&core, &work).await;
    let hold = core
        .shared
        .supervisor
        .hold_restart()
        .await
        .expect("ready server");
    core.shared.plugin_refresh.request(&chat);
    let mut switching = Box::pin(crate::on_demand::switch(
        core.shared.clone(),
        chat.clone(),
        false,
        false,
    ));
    assert!(matches!(
        switching
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    assert!(
        core.shared.plugin_refresh.pending(&chat),
        "the old server must not consume pending reopen work during a restart hold"
    );
    drop(hold);
    tokio::time::timeout(Duration::from_secs(20), switching)
        .await
        .unwrap()
        .unwrap();
    core.shutdown().await;
    api.task.abort();
}
