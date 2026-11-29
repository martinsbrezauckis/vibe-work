//! Real pinned Vibe recovery of the saved new-chat default after a vault unlock.
//! A Vibe started without a usable catalog keeps reporting the saved default unpinned in the same process; Core asks
//! the supervisor for one fresh process after the unlock when no chat is busy. The parent fixture supplies the
//! isolated key service and the local catalog and model endpoint; no real credential is used.
use super::*;

#[path = "restartrace_cached_paths_tests.rs"]
mod restartrace_cached_paths_tests;
#[path = "restartrace_round2_tests.rs"]
mod restartrace_round2_tests;
#[path = "restartrace_status_tests.rs"]
mod restartrace_status_tests;

const GLM: &str = "zai-glm-5-3-flash";

fn glm_config(root: &Path, catalog: bool, policy: &str) -> PathBuf {
    let config = root.join("vibe-home/config.toml");
    std::fs::write(
        &config,
        format!(
            "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
             enable_model_catalog = {catalog}\nactive_model = '{GLM}'\ndefault_approval_policy = '{policy}'\n"
        ),
    )
    .unwrap();
    config
}

fn generation(core: &crate::Core) -> Option<u64> {
    match &*core.shared.supervisor.state().borrow() {
        vw_supervisor::SupervisorState::Ready { generation, .. } => Some(*generation),
        _ => None,
    }
}

fn lobby_summary(read: &Value) -> Value {
    json!({
        "pin": read["config"]["activeModelPinned"],
        "active": read["config"]["activeModel"]["alias"],
        "thinking": read["config"]["activeModel"]["thinking"],
        "default": read["config"]["defaultModelAlias"],
        "saved": read["savedDefaultUnresolved"],
    })
}

async fn unlock(core: &crate::Core) -> crate::CommandResult {
    let unlocked = core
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
    assert!(matches!(
        unlocked,
        crate::CommandResult::Done {} | crate::CommandResult::RecoveryNotice { .. }
    ));
    unlocked
}

pub(super) async fn new_chat(core: &crate::Core, work: &Path, policy: &str) -> String {
    let mut config = json!({"cwd":work,"trustWorkspace":true});
    if policy != "auto-approve" {
        config["approvalPolicy"] = json!(policy);
    }
    let started = core
        .execute(
            crate::Origin::Ui,
            crate::Command::StartSession {
                agent_config: Some(config),
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Session { snapshot, .. } = started else {
        panic!("expected a new chat")
    };
    snapshot.session_id
}

async fn send(core: &crate::Core, id: &str, text: &str) {
    core.execute(
        crate::Origin::Ui,
        crate::Command::StartTurn {
            session_id: id.to_owned(),
            message: vec![json!({"type":"text","text":text})],
            client_user_message_id: None,
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn defaultpin_locked_start_unlock_restarts_once_and_new_chat_runs_saved_glm_low() {
    for policy in ["accept-edits", "auto-approve"] {
        locked_start_unlock_new_chat(policy).await;
    }
}

#[allow(clippy::too_many_lines)] // Locked start, unlock, one restart and first Send share a disposable setup.
async fn locked_start_unlock_new_chat(policy: &str) {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let config = glm_config(root.path(), true, policy);
    let original = std::fs::read_to_string(&config).unwrap();
    // A vault with a key, then a fresh key service: the next start is locked, like "password each time".
    drop(isolated_keys(root.path(), &api).await);
    let keys = restarted_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    // The lobby reads its config before the person unlocks (the app reads it at start).
    let locked = call(&core, "config/read", json!({})).await;
    eprintln!("DEFAULTPIN R locked={}", lobby_summary(&locked));
    assert_eq!(locked["config"]["activeModelPinned"], false, "{locked}");
    assert_eq!(locked["savedDefaultUnresolved"]["alias"], GLM, "{locked}");
    assert_eq!(generation(&core), Some(1));

    let unlock_started = std::time::Instant::now();
    unlock(&core).await;
    let unlock_ms = unlock_started.elapsed().as_millis();
    let unlocked_at = std::time::Instant::now();
    // The unlock answers once the restarted server is ready; a read still meeting the restart is retried.
    let mut lobby = Value::Null;
    for _ in 0..150 {
        let read = core
            .execute(
                crate::Origin::Ui,
                crate::Command::Call {
                    method: "config/read".into(),
                    params: json!({}),
                    confirmation_token: None,
                },
            )
            .await;
        if let Ok(crate::CommandResult::Reply { result, .. }) = read {
            lobby = result;
            if lobby["config"]["activeModelPinned"] == true {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    eprintln!("DEFAULTPIN R unlock_ms={unlock_ms}");
    eprintln!(
        "DEFAULTPIN R after_unlock={} after_ms={} generation={:?} routes={:?}",
        lobby_summary(&lobby),
        unlocked_at.elapsed().as_millis(),
        generation(&core),
        api.routes.lock().unwrap()
    );
    assert_eq!(lobby["config"]["activeModelPinned"], true, "{lobby}");
    assert_eq!(lobby["config"]["activeModel"]["alias"], GLM, "{lobby}");
    assert!(lobby["savedDefaultUnresolved"].is_null(), "{lobby}");
    assert_eq!(generation(&core), Some(2), "exactly one restart");
    // At most once per unlock: nothing asks again later.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(generation(&core), Some(2), "no second restart");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);

    // New chat, implicit model: the composer applies the saved thinking preference (`composerDefaults.ts`) as a
    // thinking-only pick before the first message; the model stays Vibe's pinned default.
    let id = new_chat(&core, &work, policy).await;
    let runtime = call(&core, "runtime/read", json!({"sessionId":id})).await;
    assert_eq!(runtime["runtime"]["activeApprovalPolicy"]["name"], policy);
    assert_eq!(
        runtime["runtime"]["config"]["activeModel"]["alias"], GLM,
        "{runtime}"
    );
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            model_name: None,
            model_display_name: None,
            session_id: id.clone(),
            model_alias: None,
            reasoning_effort: Some("low".into()),
        },
    )
    .await
    .unwrap();
    send(&core, &id, "New chat after unlock.").await;
    let request = api.wait_for(GLM).await;
    eprintln!(
        "DEFAULTPIN R first_send policy={policy} model={} effort={}",
        request["model"], request["reasoning_effort"]
    );
    assert_eq!(request["model"], GLM, "{request}");
    assert_eq!(request["reasoning_effort"], "low", "{request}");
    wait_completed(&core, &id).await;
    assert_eq!(generation(&core), Some(2));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One fixture holds an approval card across a lock and unlock.
async fn defaultpin_unlock_with_open_approval_keeps_guard_and_does_not_restart() {
    // No catalog rows: Vibe cannot resolve the saved GLM and reports it unpinned, while the local
    // Large 4 row still answers turns through the unlocked key.
    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let config = glm_config(root.path(), true, "accept-edits");
    let original = std::fs::read_to_string(&config).unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let before = call(&core, "config/read", json!({})).await;
    eprintln!("DEFAULTPIN R busy_before={}", lobby_summary(&before));
    assert_eq!(before["config"]["activeModelPinned"], false, "{before}");
    assert_eq!(before["savedDefaultUnresolved"]["alias"], GLM, "{before}");

    let id = new_chat(&core, &work, "accept-edits").await;
    // An explicit pick of the local row: the unreachable catalog cannot check the saved default.
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            model_name: None,
            model_display_name: None,
            session_id: id.clone(),
            model_alias: Some("mistral-large-4-0".into()),
            reasoning_effort: None,
        },
    )
    .await
    .unwrap();
    send(&core, &id, "defaultpin-approval: run the command.").await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while !core.shared.store.view(&id).is_some_and(|view| {
            view.state["activeCallbacks"]
                .as_array()
                .is_some_and(|callbacks| {
                    callbacks
                        .iter()
                        .any(|callback| callback["state"]["status"] == "open")
                })
        }) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the chat shows an approval card");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(crate::recovery::working(&core.shared, &id));
    let view = core.shared.store.view(&id).unwrap();
    eprintln!(
        "DEFAULTPIN R busy_state status={} callbacks={}",
        view.state
            .pointer("/session/status")
            .cloned()
            .unwrap_or(Value::Null),
        view.state
            .pointer("/activeCallbacks")
            .cloned()
            .unwrap_or(Value::Null)
    );

    let callbacks = view.state["activeCallbacks"].clone();
    assert_eq!(callbacks[0]["state"]["status"], "open", "{callbacks}");
    assert_eq!(
        callbacks[0]["detail"]["effect"]["toolName"], "file_system.bash",
        "{callbacks}"
    );
    assert_eq!(
        callbacks[0]["detail"]["effect"]["input"]["command"], "printf x > dp.txt",
        "{callbacks}"
    );
    assert!(callbacks[0]["callbackId"].is_string(), "{callbacks}");
    assert!(
        callbacks.as_array().is_some_and(|all| !all.is_empty()),
        "a real approval is open: {view:?}"
    );
    assert!(
        !work.join("dp.txt").exists(),
        "the unapproved command must not run"
    );
    keys.lock();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let result = unlock(&core).await;
    assert!(matches!(
        result,
        crate::CommandResult::RecoveryNotice { .. }
    ));
    tokio::time::sleep(Duration::from_secs(4)).await;
    let after = call(&core, "config/read", json!({})).await;
    eprintln!(
        "DEFAULTPIN R busy_after={} generation={:?} working={}",
        lobby_summary(&after),
        generation(&core),
        crate::recovery::working(&core.shared, &id)
    );
    assert_eq!(
        generation(&core),
        Some(1),
        "no restart while a chat is busy"
    );
    assert!(crate::recovery::working(&core.shared, &id));
    assert_eq!(
        core.shared.store.view(&id).unwrap().state["activeCallbacks"],
        callbacks
    );
    assert!(!work.join("dp.txt").exists());
    // The guard stays: Core still marks the saved default as unconfirmed.
    assert_eq!(after["config"]["activeModelPinned"], false, "{after}");
    assert_eq!(after["savedDefaultUnresolved"]["alias"], GLM, "{after}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One fixture holds unlock between its idle check and restart while another chat starts.
async fn unlock_idle_check_does_not_cut_a_second_chats_new_approval_turn() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    use tokio::sync::oneshot;

    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    glm_config(root.path(), true, "accept-edits");
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();

    let chat = new_chat(&core, &work, "accept-edits").await;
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
    send(&core, &chat, "First turn finishes before the unlock.").await;
    wait_completed(&core, &chat).await;
    assert!(!crate::recovery::working(&core.shared, &chat));
    assert!(!crate::recovery::never_ran(&core.shared, &chat));
    let second_chat = new_chat(&core, &work, "accept-edits").await;
    assert_ne!(chat, second_chat);
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            model_name: None,
            model_display_name: None,
            session_id: second_chat.clone(),
            model_alias: Some("mistral-large-4-0".into()),
            reasoning_effort: None,
        },
    )
    .await
    .unwrap();
    send(&core, &second_chat, "Its first turn finishes too.").await;
    wait_completed(&core, &second_chat).await;
    assert!(!crate::recovery::working(&core.shared, &second_chat));
    assert!(!crate::recovery::never_ran(&core.shared, &second_chat));

    keys.lock();
    let (entered_tx, entered_rx) = oneshot::channel();
    let (resume_tx, resume_rx) = oneshot::channel();
    crate::default_recovery::barrier::install(
        &core.shared,
        crate::default_recovery::barrier::Hook {
            entered: entered_tx,
            resume: resume_rx,
        },
    );
    let unlock_core = core.clone();
    let unlock_task = tokio::spawn(async move { unlock(&unlock_core).await });
    tokio::time::timeout(Duration::from_secs(20), entered_rx)
        .await
        .expect("unlock reached the post-idle barrier")
        .unwrap();

    let mut events = core.shared.events.subscribe();
    let send_core = core.clone();
    let send_chat = second_chat.clone();
    let send_task = async move {
        send(
            &send_core,
            &send_chat,
            "defaultpin-shell-approval: run a command.",
        )
        .await;
    };
    tokio::pin!(send_task);
    let admission_held = core.shared.supervisor.current().is_none();
    if admission_held {
        assert!(matches!(
            send_task
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop())),
            Poll::Pending
        ));
    } else {
        // The old ordering admits this send on the old server while unlock is paused.
        send_task.as_mut().await;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let crate::CoreEvent::CallbackOpened { session_id, .. } =
                    events.recv().await.unwrap()
                    && session_id == second_chat
                {
                    break;
                }
            }
        })
        .await
        .expect("the second chat reached its approval card before restart");
    }
    resume_tx.send(()).unwrap();
    unlock_task.await.unwrap();
    if admission_held {
        send_task.as_mut().await;
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let crate::CoreEvent::CallbackOpened { session_id, .. } =
                    events.recv().await.unwrap()
                    && session_id == second_chat
                {
                    break;
                }
            }
        })
        .await
        .expect("the held send ran on the new server");
        assert_eq!(generation(&core), Some(2));
    } else {
        assert_eq!(
            generation(&core),
            Some(1),
            "busy chat must keep the old server"
        );
    }
    assert!(crate::recovery::working(&core.shared, &second_chat));
    assert!(
        core.shared
            .gate
            .open_callbacks()
            .iter()
            .any(|card| card.session_id == second_chat)
    );
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn stop_queued_during_unlock_hold_runs_after_restart_without_deadlock() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    use tokio::sync::oneshot;

    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    glm_config(root.path(), true, "accept-edits");
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let chat = new_chat(&core, &work, "accept-edits").await;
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
    send(&core, &chat, "First turn finishes before the unlock.").await;
    wait_completed(&core, &chat).await;
    assert!(!crate::recovery::working(&core.shared, &chat));
    keys.lock();

    let (entered_tx, entered_rx) = oneshot::channel();
    let (resume_tx, resume_rx) = oneshot::channel();
    crate::default_recovery::barrier::install(
        &core.shared,
        crate::default_recovery::barrier::Hook {
            entered: entered_tx,
            resume: resume_rx,
        },
    );
    let unlock_core = core.clone();
    let unlock_task = tokio::spawn(async move { unlock(&unlock_core).await });
    tokio::time::timeout(Duration::from_secs(20), entered_rx)
        .await
        .expect("unlock reached the post-idle barrier")
        .unwrap();
    assert!(core.shared.supervisor.current().is_none());

    let stop = core.execute(
        crate::Origin::Ui,
        crate::Command::StopSession {
            session_id: chat.clone(),
        },
    );
    tokio::pin!(stop);
    assert!(matches!(
        stop.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    resume_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(20), unlock_task)
        .await
        .expect("unlock did not deadlock with Stop")
        .unwrap();
    let stopped = tokio::time::timeout(Duration::from_secs(20), stop)
        .await
        .expect("Stop did not resume after unlock")
        .unwrap();
    assert!(
        matches!(stopped, crate::CommandResult::Reply { result, .. } if result["stopped"] == true)
    );
    assert_eq!(generation(&core), Some(2));
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn approval_answer_waits_for_hold_and_reaches_the_same_server_after_release() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    glm_config(root.path(), true, "accept-edits");
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let chat = new_chat(&core, &work, "accept-edits").await;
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
    let mut events = core.shared.events.subscribe();
    send(&core, &chat, "defaultpin-shell-approval: run a command.").await;
    let callback_id = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let crate::CoreEvent::CallbackOpened {
                session_id,
                callback_id,
                ..
            } = events.recv().await.unwrap()
                && session_id == chat
            {
                break callback_id;
            }
        }
    })
    .await
    .expect("approval card opened");
    let before_pid = core.shared.supervisor.server_pid();
    let hold = core.shared.supervisor.hold_restart().await.unwrap();
    assert!(core.shared.supervisor.current().is_none());
    let answer = core.execute(
        crate::Origin::Ui,
        crate::Command::AnswerCallback {
            session_id: chat,
            callback_id,
            output: json!({"type":"approval","decision":{"type":"approve"}}),
        },
    );
    tokio::pin!(answer);
    assert!(matches!(
        answer
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    drop(hold);
    tokio::time::timeout(Duration::from_secs(20), answer)
        .await
        .expect("approval answer resumed after hold")
        .unwrap();
    assert_eq!(generation(&core), Some(1));
    assert_eq!(core.shared.supervisor.server_pid(), before_pid);
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn hold_waits_for_an_admitted_turn_before_the_busy_check() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    glm_config(root.path(), true, "accept-edits");
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let chat = new_chat(&core, &work, "accept-edits").await;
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
    send(&core, &chat, "First turn finishes before the hold.").await;
    wait_completed(&core, &chat).await;
    assert!(!crate::recovery::working(&core.shared, &chat));

    let refresh = core.shared.plugin_refresh.lock(&chat).await;
    let mut events = core.shared.events.subscribe();
    let turn = core.execute(
        crate::Origin::Ui,
        crate::Command::StartTurn {
            session_id: chat.clone(),
            message: vec![
                json!({"type":"text","text":"defaultpin-shell-approval: run a command."}),
            ],
            client_user_message_id: None,
        },
    );
    tokio::pin!(turn);
    assert!(matches!(
        turn.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    let hold = core.shared.supervisor.hold_restart();
    tokio::pin!(hold);
    assert!(matches!(
        hold.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
    drop(refresh);
    turn.await.unwrap();
    let hold = hold
        .await
        .expect("hold acquires after admitted command finishes");
    assert!(core.shared.supervisor.current().is_none());
    assert!(crate::recovery::working(&core.shared, &chat));
    drop(hold);
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let crate::CoreEvent::CallbackOpened { session_id, .. } =
                events.recv().await.unwrap()
                && session_id == chat
            {
                break;
            }
        }
    })
    .await
    .expect("admitted turn reached its approval card");
    assert_eq!(generation(&core), Some(1));
    core.shutdown().await;
    api.task.abort();
}
