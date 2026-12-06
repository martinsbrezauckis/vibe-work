//! A scheduled loop must never use Vibe's stale model after a restart without a catalog.
//! The pinned local server saves an old Large 4 turn and a newer unsent GLM chat choice.
use super::*;

async fn unlocked_restarted_keys(root: &Path, api: &LocalModelApi) -> Arc<vw_keys::KeyService> {
    let keys = restarted_keys(root, api).await;
    keys.unlock(
        vw_vault::SecretString::new("unlockpick test password"),
        None,
    )
    .await
    .unwrap();
    keys
}

fn pending_loop_streams(api: &LocalModelApi, prompt: &str) -> Vec<Value> {
    api.requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| {
            request["stream"] == true && request["messages"].to_string().contains(prompt)
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn offline_due_loop_never_sends_with_an_older_saved_model() {
    run_case(false, "accept-edits").await;
}

#[tokio::test]
async fn manual_sends_after_a_saved_model_schedule_keep_existing_behavior() {
    run_case(true, "accept-edits").await;
}

#[tokio::test]
async fn full_access_offline_due_loop_never_sends_with_an_older_saved_model() {
    run_case(false, "auto-approve").await;
}

#[allow(clippy::too_many_lines)] // Two durable model choices and a due loop cross one real Core restart.
async fn run_case(manual_controls: bool, policy: &str) {
    const OLD: &str = "mistral-large-4-0";
    const NEW: &str = "zai-glm-5-3-flash";
    const PROMPT: &str = "unsent-pending-glm-scheduled-control";
    const REFUSAL: &str = "Scheduled loop failed: The scheduled turn was not sent because the chat's saved model choice is not available yet.";
    let online = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        format!(
            "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'mistral-large-4-0'\n\
         default_approval_policy = '{policy}'\n"
        ),
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &online).await;
    let before = keyed_core(root.path(), &work, &keys).await;
    before.register_picked_folder(&work).unwrap();
    let sid = defaultpin_restart_runtime_tests::new_chat(&before, &work, policy).await;
    before
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: sid.clone(),
                message: vec![json!({"type":"text","text":"Durably serve old Large 4."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    let first = online.wait_for(OLD).await;
    assert_eq!(first["stream"], true, "{first}");
    wait_completed(&before, &sid).await;
    let second = if manual_controls {
        let id = defaultpin_restart_runtime_tests::new_chat(&before, &work, policy).await;
        before
            .execute(
                crate::Origin::Ui,
                crate::Command::PickModel {
                    session_id: id.clone(),
                    model_alias: Some(OLD.into()),
                    reasoning_effort: None,
                    model_name: None,
                    model_display_name: None,
                },
            )
            .await
            .unwrap();
        online.requests.lock().unwrap().clear();
        before
            .execute(
                crate::Origin::DebugApi,
                crate::Command::StartTurn {
                    session_id: id.clone(),
                    message: vec![
                        json!({"type":"text","text":"Second chat establishes old model."}),
                    ],
                    client_user_message_id: None,
                },
            )
            .await
            .unwrap();
        let request = online.wait_for(OLD).await;
        assert_eq!(request["model"], OLD, "{request}");
        wait_completed(&before, &id).await;
        Some(id)
    } else {
        None
    };
    // Run now and the persisted due time drive the two phases. Keep the next automatic
    // occurrence outside the observation window even when starting the offline server is slow.
    let created = call(
        &before,
        "loops/create",
        json!({"sessionId":sid,"interval":"1h","prompt":PROMPT}),
    )
    .await;
    let loop_id = created["loop"]["id"].as_str().unwrap();
    online.requests.lock().unwrap().clear();
    call(
        &before,
        "loops/run",
        json!({"sessionId":sid,"loopId":loop_id}),
    )
    .await;
    let online_control = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(request) = pending_loop_streams(&online, PROMPT).into_iter().next() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the loop did not run on the old model while online"));
    assert_eq!(online_control["model"], OLD, "{online_control}");
    wait_completed(&before, &sid).await;

    before
        .execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                session_id: sid.clone(),
                model_alias: Some(NEW.into()),
                reasoning_effort: Some("low".into()),
                model_name: None,
                model_display_name: None,
            },
        )
        .await
        .unwrap();
    let choice = saved(root.path(), &sid);
    assert_eq!(choice["pending"]["alias"], NEW, "{choice}");
    assert_eq!(choice["remembered"]["alias"], NEW, "{choice}");
    assert!(
        pending_loop_streams(&online, PROMPT).len() == 1,
        "a scheduled turn ran again before the restart"
    );
    before.shutdown().await;
    keys.shutdown().await;
    drop(keys);
    let loop_file = root
        .path()
        .join("vibe-home/logs/session/unified")
        .join(&sid)
        .join("scheduled-loops.json");
    let mut persisted: Value = serde_json::from_slice(&std::fs::read(&loop_file).unwrap()).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    persisted["loops"][0]["next_fire_at"] = json!(now + 15.0);
    std::fs::write(&loop_file, serde_json::to_vec(&persisted).unwrap()).unwrap();
    online.set_catalog(None);
    online.requests.lock().unwrap().clear();
    let offline = online;
    let fresh_keys = unlocked_restarted_keys(root.path(), &offline).await;
    assert!(fresh_keys.speech_available());
    let after = keyed_core(root.path(), &work, &fresh_keys).await;
    let mut notices = after.subscribe(Some(sid.clone()));
    after.register_picked_folder(&work).unwrap();
    // Read Vibe directly before Core's profile/model restore. A valid old pin means
    // `_missing_pin` alone cannot name the newer Core pending choice.
    let raw = after
        .shared
        .gate
        .call(
            "session/read",
            json!({"sessionId":sid,"history":{"limit":1},"turns":{"limit":1}}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(raw.result["state"]["session"]["model"], OLD, "{raw:?}");
    let resumed = tokio::time::timeout(
        Duration::from_secs(20),
        after.execute(
            crate::Origin::Ui,
            crate::Command::ResumeSession {
                session_id: sid.clone(),
                agent_config: None,
            },
        ),
    )
    .await
    .unwrap_or_else(|_| panic!("offline resume did not finish"));
    let refusal = resumed.as_ref().err().map(|error| error.message.clone());
    if let Some(reason) = &refusal {
        assert!(
            reason.contains("model") || reason.contains("catalog") || reason.contains("Mistral"),
            "an offline refusal must name why the saved model cannot run: {reason}"
        );
    }
    if let Ok(reply) = &resumed {
        assert!(matches!(reply, crate::CommandResult::Session { .. }));
        assert!(after.shared.channels.has_channel(&sid));
        let runtime = after
            .shared
            .gate
            .call("runtime/read", json!({"sessionId":sid}), None)
            .await
            .unwrap();
        assert_eq!(
            runtime.result["runtime"]["activeApprovalPolicy"]["name"],
            policy
        );
        eprintln!("SCHEDGUARD_POLICY active={policy}");
    }
    tokio::time::sleep(Duration::from_secs(25)).await;
    let streams = pending_loop_streams(&offline, PROMPT);
    let loop_state = call(&after, "loops/list", json!({"sessionId":sid})).await;
    let raw_after = after
        .shared
        .gate
        .call(
            "session/read",
            json!({"sessionId":sid,"history":{"limit":30},"turns":{"limit":2}}),
            None,
        )
        .await
        .unwrap();
    let state = &raw_after.result["state"];
    let mut observed_notices = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(10), notices.next()).await
    {
        match event {
            crate::CoreEvent::Alert { message, .. } => observed_notices.push(message),
            crate::CoreEvent::Change {
                change: crate::SessionChange::Notice { params, .. },
                ..
            } => {
                if let Some(message) = params.pointer("/warning/message").and_then(Value::as_str) {
                    observed_notices.push(message.to_owned());
                }
            }
            _ => {}
        }
    }
    let refused_ticks = observed_notices
        .iter()
        .filter(|message| message.as_str() == REFUSAL)
        .count();
    eprintln!("SCHEDGUARD_NOTICES refused_ticks={refused_ticks} messages={observed_notices:?}");
    let explicit_failure = refused_ticks == 1
        || refusal.is_some()
        || state["history"]
            .to_string()
            .contains("Scheduled loop failed:")
        || state["turns"][0]["status"] == "failed";
    eprintln!(
        "UNSENT_PENDING_LOOP raw_before={} saved_pending={} resumed={resumed:?} streams={streams:?} loops={loop_state} raw_after_model={} failure={explicit_failure}",
        raw.result["state"]["session"]["model"],
        choice["pending"]["alias"],
        state["session"]["model"]
    );
    if manual_controls {
        call(
            &after,
            "loops/delete",
            json!({"sessionId":sid,"loopId":loop_id}),
        )
        .await;
        if !streams.is_empty() {
            wait_completed(&after, &sid).await;
        }
        manual_control(&after, &offline, &sid, second.as_deref().unwrap(), OLD, NEW).await;
        after.shutdown().await;
        fresh_keys.shutdown().await;
        offline.task.abort();
        return;
    }
    assert!(
        streams.iter().all(|request| request["model"] == NEW),
        "automatic loop sent the old valid Vibe pin before Core applied the pending choice: {streams:?}"
    );
    assert!(
        streams.len() <= 1,
        "one due loop fired more than once: {streams:?}"
    );
    assert!(
        !streams.is_empty() || explicit_failure,
        "no stream and no explicit refusal after the due tick: {loop_state} {state}"
    );
    if streams.is_empty() && refusal.is_none() {
        assert_eq!(refused_ticks, 1, "one due tick gives one plain refusal");
        assert!(
            loop_state["loops"][0]["nextFireAt"].as_f64().unwrap()
                > persisted["loops"][0]["next_fire_at"].as_f64().unwrap(),
            "the refused occurrence must be consumed: {loop_state}"
        );
    }
    after.shutdown().await;
    fresh_keys.shutdown().await;
    offline.task.abort();
}

async fn manual_control(
    core: &crate::Core,
    api: &LocalModelApi,
    saved_chat: &str,
    second_chat: &str,
    old: &str,
    pending: &str,
) {
    for origin in [crate::Origin::Ui, crate::Origin::DebugApi] {
        api.requests.lock().unwrap().clear();
        let result = core
            .execute(
                origin,
                crate::Command::StartTurn {
                    session_id: saved_chat.into(),
                    message: vec![json!({"type":"text","text":"Offline pending manual control."})],
                    client_user_message_id: None,
                },
            )
            .await;
        let error = result.unwrap_err();
        assert!(
            error.message.contains("Mistral")
                || error.message.contains("model")
                || error.message.contains("network"),
            "manual refusal did not name its reason: {error:?}"
        );
        assert!(
            api.requests
                .lock()
                .unwrap()
                .iter()
                .all(|request| request["stream"] != true),
            "manual Send dispatched while its saved model was unconfirmed"
        );
        eprintln!(
            "SCHEDGUARD_MANUAL pending={pending} origin={origin:?} refusal={}",
            error.message
        );
    }
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            session_id: saved_chat.into(),
            model_alias: Some(old.into()),
            reasoning_effort: None,
            model_name: None,
            model_display_name: None,
        },
    )
    .await
    .unwrap();
    for origin in [crate::Origin::Ui, crate::Origin::DebugApi] {
        api.requests.lock().unwrap().clear();
        let started = core
            .execute(
                origin,
                crate::Command::StartTurn {
                    session_id: saved_chat.into(),
                    message: vec![
                        json!({"type":"text","text":"Manual old model after explicit pick."}),
                    ],
                    client_user_message_id: None,
                },
            )
            .await
            .unwrap();
        let request = api.wait_for(old).await;
        assert_eq!(request["model"], old, "{request}");
        wait_manual_completed(core, saved_chat, &started).await;
        eprintln!(
            "SCHEDGUARD_MANUAL picked={old} origin={origin:?} wire={}",
            request["model"]
        );
    }
    api.requests.lock().unwrap().clear();
    let started = core
        .execute(
            crate::Origin::DebugApi,
            crate::Command::StartTurn {
                session_id: second_chat.into(),
                message: vec![json!({"type":"text","text":"Second chat remains on old model."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    let request = api.wait_for(old).await;
    assert_eq!(request["model"], old, "{request}");
    wait_manual_completed(core, second_chat, &started).await;
    eprintln!(
        "SCHEDGUARD_MANUAL second_chat={} origin=DebugApi wire={}",
        second_chat, request["model"]
    );
}

// A one-turn read can still expose an earlier completed turn while this manual turn runs.
// Wait for the returned turn itself and idle before the next origin is allowed to Send.
async fn wait_manual_completed(core: &crate::Core, session: &str, started: &crate::CommandResult) {
    let crate::CommandResult::Reply { result, .. } = started else {
        panic!("manual Send must return the started turn")
    };
    let expected = result["turn"]["id"].as_str().unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let read = call(
                core,
                "session/read",
                json!({"sessionId":session,"history":{"limit":1},"turns":{"limit":2}}),
            )
            .await;
            let state = &read["state"];
            let turn = state["turns"]
                .as_array()
                .and_then(|turns| turns.iter().find(|turn| turn["id"] == expected));
            match turn.and_then(|turn| turn["status"].as_str()) {
                Some("completed") if state["session"]["status"]["type"] == "idle" => {
                    eprintln!(
                        "SCHEDGUARD_COMPLETION expected={expected} status={} turn={turn:?}",
                        state["session"]["status"]
                    );
                    return;
                }
                Some("failed" | "interrupted") => panic!("manual turn did not complete: {turn:?}"),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .expect("the exact manual turn must complete and release the session");
}
