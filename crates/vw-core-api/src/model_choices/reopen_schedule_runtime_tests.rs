//! Pinned Vibe 3.1.5: an old, still offered durable pin must not let a scheduled turn outrun
//! Core's newer, unsent saved pick after a cold restart.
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

fn loop_turn_diagnostics(read: &Value, prompt: &str, manual: &str) -> Vec<Value> {
    let history = read["state"]["history"].as_array();
    read["state"]["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|turn| {
            let input = turn["inputEntryId"].as_str();
            let turn_id = turn["id"].as_str();
            let entry = history.and_then(|entries| {
                entries.iter().find(|entry| {
                    entry["role"] == "user"
                        && (input.is_some_and(|id| entry["id"] == id)
                            || turn_id.is_some_and(|id| entry["turnId"] == id))
                })
            });
            let loop_marker = entry.and_then(|entry| {
                entry["userDisplayContent"]["content"]
                    .as_array()
                    .and_then(|blocks| {
                        blocks.iter().find(|block| block["type"] == "vibe.scheduled_loop")
                    })
            });
            json!({
                "id":turn["id"],"status":turn["status"],
                "startedAt":turn["startedAt"],"inputEntryId":turn["inputEntryId"],
                "source":entry.map(|entry| &entry["source"]),
                "isLoopMarker":loop_marker.is_some(),
                "loopId":loop_marker.map(|marker| &marker["loopId"]),
                "firedAt":loop_marker.map(|marker| &marker["firedAt"]),
                "matchesScheduledPrompt":entry.is_some_and(|entry| entry["content"].to_string().contains(prompt)),
                "matchesManual":entry.is_some_and(|entry| entry["content"].to_string().contains(manual))
            })
        })
        .collect()
}

async fn wait_newest_turn_completed(core: &crate::Core, id: &str, earlier: &[String]) -> String {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let read = call(
                core,
                "session/read",
                json!({"sessionId":id,"history":{"limit":1},"turns":{"limit":30}}),
            )
            .await;
            // Vibe's turns are chronological; the last new turn is the one whose
            // just-observed stream must finish before the manual control runs.
            if let Some(turn) = read["state"]["turns"].as_array().and_then(|turns| {
                turns.iter().rev().find(|turn| {
                    turn["id"]
                        .as_str()
                        .is_some_and(|new| !earlier.iter().any(|old| old == new))
                })
            }) {
                match turn["status"].as_str() {
                    Some("completed") if read["state"]["session"]["status"]["type"] == "idle" => {
                        return turn["id"].as_str().unwrap().to_owned();
                    }
                    Some("failed" | "interrupted") => panic!("observed loop turn failed: {turn}"),
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("observed loop turn did not finish within 15 seconds"))
}

async fn wait_recovered_loop_before_send(
    core: &crate::Core,
    api: &LocalModelApi,
    id: &str,
    prior: &Value,
    expected: &str,
    prompt: &str,
    manual: &str,
) {
    let earlier: Vec<_> = prior["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|turn| turn["id"].as_str().map(str::to_owned))
        .collect();
    let read = core
        .shared
        .gate
        .call(
            "session/read",
            json!({"sessionId":id,"history":{"limit":30},"turns":{"limit":30}}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(read.result["state"]["session"]["model"], expected);
    let turns = loop_turn_diagnostics(&read.result, prompt, manual);
    let scheduled = turns
        .iter()
        .rev()
        .find(|turn| {
            turn["id"]
                .as_str()
                .is_some_and(|id| !earlier.iter().any(|old| old == id))
                && turn["isLoopMarker"] == true
                && turn["matchesScheduledPrompt"] == true
                && turn["matchesManual"] == false
        })
        .unwrap_or_else(|| panic!("busy Send had no new recovered scheduled turn: {turns:?}"));
    let scheduled_id = scheduled["id"].as_str().unwrap().to_owned();
    let model = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(request) = pending_loop_streams(api, prompt).into_iter().next() {
                break request["model"].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("recovered scheduled turn did not reach the provider within 15 seconds");
    assert_eq!(
        model, expected,
        "recovered scheduled wire used another model"
    );
    let completed = wait_newest_turn_completed(core, id, &earlier).await;
    assert_eq!(
        completed, scheduled_id,
        "a different turn completed after the busy Send"
    );
    assert_eq!(
        pending_loop_streams(api, prompt).len(),
        1,
        "recovered due item streamed twice"
    );
    eprintln!("SEND_ONLY_RECOVERED_LOOP_PASS wire={model} completed={completed} due_streams=1");
}

// A refused or completed scheduled attempt advances the persisted due time. The wait ends on that event; the
// bound only catches a scheduler that never consumes it, including on a loaded machine.
async fn wait_for_due_consumption(path: &Path, previous: f64) {
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let advanced = std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|value| value["loops"][0]["next_fire_at"].as_f64())
                .is_some_and(|next| next > previous);
            if advanced {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the scheduled occurrence was never consumed");
}

#[tokio::test]
async fn due_occurrence_waits_for_the_saved_schedule_to_advance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scheduled-loops.json");
    std::fs::write(&path, r#"{"loops":[{"next_fire_at":100.0}]}"#).unwrap();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(100),
            wait_for_due_consumption(&path, 100.0)
        )
        .await
        .is_err(),
        "an unchanged due time must not be accepted"
    );
    std::fs::write(&path, r#"{"loops":[{"next_fire_at":130.0}]}"#).unwrap();
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_for_due_consumption(&path, 100.0),
    )
    .await
    .expect("the saved schedule advanced");
}

#[tokio::test]
async fn unsent_pending_model_is_not_overtaken_by_a_scheduled_old_pin() {
    Box::pin(run_unsent_pending_loop(false)).await;
}

#[tokio::test]
async fn unsent_pending_model_send_recovers_after_catalog_returns() {
    Box::pin(run_unsent_pending_loop(true)).await;
}

#[allow(clippy::too_many_lines)] // Two durable model choices and a due loop cross one real Core restart.
async fn run_unsent_pending_loop(recover_by_send: bool) {
    const OLD: &str = "mistral-large-4-0";
    const NEW: &str = "zai-glm-5-3-flash";
    const PROMPT: &str = "unsent-pending-glm-scheduled-control";
    const SEND: &str = "unsent-pending-glm-send-only-recovery";
    const MANUAL: &str = "unsent-pending-glm-manual-return-control";
    const OTHER_PROMPT: &str = "unsent-pending-second-chat-large4-control";
    let online = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'mistral-large-4-0'\n\
         default_approval_policy = 'accept-edits'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &online).await;
    let before = keyed_core(root.path(), &work, &keys).await;
    before.register_picked_folder(&work).unwrap();
    let sid = defaultpin_restart_runtime_tests::new_chat(&before, &work, "accept-edits").await;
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
    let seeded = call(
        &before,
        "session/read",
        json!({"sessionId":sid,"history":{"limit":1},"turns":{"limit":30}}),
    )
    .await;
    let seed_turn = seeded["state"]["turns"]
        .as_array()
        .and_then(|turns| turns.last())
        .and_then(|turn| turn["id"].as_str())
        .unwrap()
        .to_owned();
    let created = call(
        &before,
        "loops/create",
        json!({"sessionId":sid,"interval":"30s","prompt":PROMPT}),
    )
    .await;
    assert!(created["loop"]["id"].as_str().is_some(), "{created}");
    online.requests.lock().unwrap().clear();
    // Use the automatic first timer tick so the same control works on the published app.
    let online_control = tokio::time::timeout(Duration::from_secs(45), async {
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
    let online_loop_turn = wait_newest_turn_completed(&before, &sid, &[seed_turn]).await;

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
    let mut events = after.subscribe(Some(sid.clone()));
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
    if let Ok(reply) = &resumed {
        assert!(matches!(reply, crate::CommandResult::Session { .. }));
        assert!(after.shared.channels.has_channel(&sid));
    }
    // The old 45-second window is a negative observation: an old-model stream must not appear at any point
    // during it. Keep that full window AND wait for the actual due occurrence to finish, even on a slow host.
    tokio::join!(
        wait_for_due_consumption(
            &loop_file,
            persisted["loops"][0]["next_fire_at"].as_f64().unwrap(),
        ),
        tokio::time::sleep(Duration::from_secs(45)),
    );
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
    // Vibe's warning is transient: it is emitted to the client, not saved in session history.
    let mut notices = Vec::new();
    for _ in 0..256 {
        let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(5), events.next()).await
        else {
            break;
        };
        match event {
            crate::CoreEvent::Alert { message, .. } => notices.push(message),
            crate::CoreEvent::Change {
                change: crate::SessionChange::Notice { params, .. },
                ..
            } => notices.push(params.to_string()),
            _ => {}
        }
    }
    let stream_models: Vec<_> = streams
        .iter()
        .map(|request| request["model"].clone())
        .collect();
    let explicit_failure = refusal.is_some()
        || notices
            .iter()
            .any(|notice| notice.contains("Scheduled loop failed:"))
        || state["history"]
            .to_string()
            .contains("Scheduled loop failed:")
        || state["turns"][0]["status"] == "failed";
    eprintln!(
        "UNSENT_PENDING_LOOP raw_before={} saved_pending={} resumed_ok={} stream_models={stream_models:?} notices={notices:?} loops={loop_state} raw_after_model={} failure={explicit_failure}",
        raw.result["state"]["session"]["model"],
        choice["pending"]["alias"],
        resumed.is_ok(),
        state["session"]["model"]
    );
    assert!(
        streams.iter().all(|request| request["model"] == NEW),
        "automatic loop sent the old valid Vibe pin before Core applied the pending choice: {stream_models:?}"
    );
    assert!(
        !streams.is_empty() || explicit_failure,
        "no stream and no explicit refusal after the due tick: {loop_state} {state}"
    );
    // The same app Core stays alive: restore the local catalog, then make a fresh explicit
    // choice. The saved choice must be verified before a scheduled turn uses it.
    offline.set_catalog(Some((true, false)));
    offline.requests.lock().unwrap().clear();
    let returned = offline;
    if recover_by_send {
        assert!(
            after.shared.channels.has_channel(&sid),
            "send-only recovery requires the refused chat to remain attached"
        );
        assert_eq!(saved(root.path(), &sid)["pending"]["alias"], NEW);
        let command = crate::Command::StartTurn {
            session_id: sid.clone(),
            message: vec![json!({"type":"text","text":SEND})],
            client_user_message_id: None,
        };
        let mut started = after.execute(crate::Origin::Ui, command.clone()).await;
        if let Err(error) = &started {
            assert_eq!(error.server_code.as_deref(), Some("conflict"), "{error:?}");
            assert_eq!(
                error.message,
                "A reply is still running. Answer the pending approval or press Stop, then try again."
            );
            // SETTLE can release this due item before the manual call is forwarded. Observe its
            // own GLM wire and idle completion; a stale marker or wrong model still fails.
            wait_recovered_loop_before_send(&after, &returned, &sid, state, NEW, PROMPT, SEND)
                .await;
            started = after.execute(crate::Origin::Ui, command).await;
        }
        assert!(
            started.is_ok(),
            "Send after the catalog returned could not retry the saved GLM pick: {started:?}; saved={}",
            saved(root.path(), &sid)
        );
        let sent = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(request) = pending_loop_streams(&returned, SEND).into_iter().next() {
                    return request;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|error| panic!("Send did not reach returned model API: {error:?}"));
        assert_eq!(sent["model"], NEW, "{sent}");
        eprintln!(
            "UNSENT_PENDING_SEND_RECOVERY_PASS saved={NEW} wire={}",
            sent["model"]
        );
        after.shutdown().await;
        fresh_keys.shutdown().await;
        returned.task.abort();
        return;
    }
    // Observe the old turn identities before any normal UI refresh can restore the saved choice.
    let earlier = after
        .shared
        .gate
        .call(
            "session/read",
            json!({"sessionId":sid,"history":{"limit":1},"turns":{"limit":30}}),
            None,
        )
        .await
        .unwrap()
        .result;
    if !after.shared.channels.has_channel(&sid) {
        let reopened = after
            .execute(
                crate::Origin::Ui,
                crate::Command::ResumeSession {
                    session_id: sid.clone(),
                    agent_config: None,
                },
            )
            .await
            .unwrap_or_else(|error| panic!("explicit UI resume after catalog return: {error:?}"));
        assert!(matches!(reopened, crate::CommandResult::Session { .. }));
    }
    let mut earlier_turns: Vec<_> = earlier["state"]["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|turn| turn["id"].as_str().map(str::to_owned))
        .collect();
    if !earlier_turns.iter().any(|id| id == &online_loop_turn) {
        earlier_turns.push(online_loop_turn);
    }
    // Reopening the chat refreshes its attached runtime. The global new-chat catalog refresh
    // is a separate workflow; this read restores the saved chat choice through its normal path.
    let refreshed = call(&after, "runtime/read", json!({"sessionId":sid})).await;
    assert_eq!(
        refreshed["runtime"]["config"]["activeModel"]["alias"], NEW,
        "{refreshed}"
    );
    assert_eq!(
        refreshed["runtime"]["config"]["activeModel"]["thinking"], "low",
        "{refreshed}"
    );
    eprintln!("RECOVERED_LOOP_RUNTIME_CONFIRMED earlier_turn_ids={earlier_turns:?}");
    // Keep every request since the catalog returned, including a loop released inside the read.
    // No explicit loops/run: the native timer must fire the recovered occurrence once.
    let after_restore_loop = call(&after, "loops/list", json!({"sessionId":sid})).await;
    let scheduled = tokio::time::timeout(Duration::from_secs(45), async {
        loop {
            if let Some(request) = pending_loop_streams(&returned, PROMPT).into_iter().next() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|error| {
        panic!(
            "automatic due loop did not reach the returned model API: {error:?} {after_restore_loop}"
        )
    });
    assert_eq!(scheduled["model"], NEW, "{scheduled}");
    eprintln!(
        "RECOVERED_LOOP_AFTER_OBSERVED_STREAM scheduled_stream_models={:?}",
        pending_loop_streams(&returned, PROMPT)
            .iter()
            .map(|request| request["model"].clone())
            .collect::<Vec<_>>()
    );
    // Delete the recurring schedule after its real GLM request. The current turn
    // can finish, but no later 30-second tick may race the manual Send control.
    let deleted = call(
        &after,
        "loops/delete",
        json!({"sessionId":sid,"loopId":created["loop"]["id"]}),
    )
    .await;
    assert_eq!(deleted["loop"]["id"], created["loop"]["id"], "{deleted}");
    let completed_loop_turn = wait_newest_turn_completed(&after, &sid, &earlier_turns).await;
    eprintln!("RECOVERED_LOOP_PRE_MANUAL_COMPLETED newest_turn={completed_loop_turn}");

    let manual_started = after
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: sid.clone(),
                message: vec![json!({"type":"text","text":MANUAL})],
                client_user_message_id: None,
            },
        )
        .await;
    if let Err(error) = manual_started {
        let read = call(
            &after,
            "session/read",
            json!({"sessionId":sid,"history":{"limit":100},"turns":{"limit":30}}),
        )
        .await;
        let turns = loop_turn_diagnostics(&read, PROMPT, MANUAL);
        panic!(
            "manual Send after accepted GLM pick; completed automatic turn={completed_loop_turn}; current_turns={turns:?}: {error:?}"
        );
    }
    let manual = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(request) = pending_loop_streams(&returned, MANUAL).into_iter().next() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|error| panic!("manual Send did not reach the returned model API: {error:?}"));
    assert_eq!(manual["model"], NEW, "{manual}");
    wait_completed(&after, &sid).await;

    // A second chat keeps the configured Large 4 default while the first uses GLM.
    let other = defaultpin_restart_runtime_tests::new_chat(&after, &work, "accept-edits").await;
    after
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: other.clone(),
                message: vec![json!({"type":"text","text":OTHER_PROMPT})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap_or_else(|error| panic!("second chat Send after first recovery: {error:?}"));
    let other_request = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(request) = pending_loop_streams(&returned, OTHER_PROMPT)
                .into_iter()
                .next()
            {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|error| panic!("second chat did not reach returned model API: {error:?}"));
    assert_eq!(other_request["model"], OLD, "{other_request}");
    wait_completed(&after, &other).await;
    let final_read = call(
        &after,
        "session/read",
        json!({"sessionId":sid,"history":{"limit":100},"turns":{"limit":30}}),
    )
    .await;
    let recovered_turns: Vec<_> = loop_turn_diagnostics(&final_read, PROMPT, MANUAL)
        .into_iter()
        .filter(|turn| {
            turn["isLoopMarker"] == true
                && turn["loopId"] == created["loop"]["id"]
                && turn["id"]
                    .as_str()
                    .is_some_and(|id| !earlier_turns.iter().any(|earlier| earlier == id))
        })
        .collect();
    assert_eq!(
        recovered_turns.len(),
        1,
        "one recovered due item must fire once: {recovered_turns:?}"
    );
    eprintln!("RECOVERED_LOOP_ONE_DUE_ITEM_ONCE turns={recovered_turns:?}");
    eprintln!(
        "UNSENT_PENDING_RECOVERY_PASS same_core=true attached_runtime_restore=true manual_model={} loop_model={} second_chat_model={}",
        manual["model"], scheduled["model"], other_request["model"]
    );
    after.shutdown().await;
    fresh_keys.shutdown().await;
    returned.task.abort();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Real online loop and immediate manual turn establish the native lifecycle control.
async fn online_loop_completion_before_manual_turn_control() {
    const MODEL: &str = "mistral-large-4-0";
    const PROMPT: &str = "online-loop-idle-control";
    const MANUAL: &str = "Online loop manual control.";
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'mistral-large-4-0'\n\
         default_approval_policy = 'accept-edits'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let sid = defaultpin_restart_runtime_tests::new_chat(&core, &work, "accept-edits").await;
    core.execute(
        crate::Origin::Ui,
        crate::Command::StartTurn {
            session_id: sid.clone(),
            message: vec![json!({"type":"text","text":"Seed online loop control."})],
            client_user_message_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(api.wait_for(MODEL).await["stream"], true);
    wait_completed(&core, &sid).await;
    let earlier = call(
        &core,
        "session/read",
        json!({"sessionId":sid,"history":{"limit":1},"turns":{"limit":30}}),
    )
    .await;
    let earlier_turns: Vec<_> = earlier["state"]["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|turn| turn["id"].as_str().map(str::to_owned))
        .collect();
    let created = call(
        &core,
        "loops/create",
        json!({"sessionId":sid,"interval":"30s","prompt":PROMPT}),
    )
    .await;
    let scheduled = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if let Some(request) = pending_loop_streams(&api, PROMPT).into_iter().next() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("online loop did not emit its model request"));
    assert_eq!(scheduled["model"], MODEL, "{scheduled}");
    let deleted = call(
        &core,
        "loops/delete",
        json!({"sessionId":sid,"loopId":created["loop"]["id"]}),
    )
    .await;
    assert_eq!(deleted["loop"]["id"], created["loop"]["id"]);
    let completed = wait_newest_turn_completed(&core, &sid, &earlier_turns).await;
    // Right after an online loop's turn completed, the chat is idle and the Send is accepted, or Vibe still settles
    // that turn for a moment and refuses the Send with the plain conflict sentence. Both are correct; the refusal must
    // not last, and an accepted Send must reach the provider on the chat's model and finish as a new turn.
    let mut conflicts = 0_u32;
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let sent = core
                .execute(
                    crate::Origin::Ui,
                    crate::Command::StartTurn {
                        session_id: sid.clone(),
                        message: vec![json!({"type":"text","text":MANUAL})],
                        client_user_message_id: None,
                    },
                )
                .await;
            match sent {
                Ok(_) => return,
                Err(error) if error.server_code.as_deref() == Some("conflict") => {
                    assert_eq!(
                        error.message,
                        "A reply is still running. Answer the pending approval or press Stop, then try again."
                    );
                    conflicts += 1;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(error) => panic!("online manual control returned unrelated error: {error:?}"),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the chat stayed busy after its online loop turn completed"));
    let request = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            if let Some(request) = pending_loop_streams(&api, MANUAL).into_iter().next() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the accepted manual Send never reached the provider"));
    assert_eq!(request["model"], MODEL, "{request}");
    let mut known = earlier_turns.clone();
    known.push(completed.clone());
    let manual_turn = wait_newest_turn_completed(&core, &sid, &known).await;
    assert_ne!(
        manual_turn, completed,
        "the manual Send finished as its own turn"
    );
    eprintln!(
        "ONLINE_LOOP_POST_IDLE manual=accepted conflicts_before={conflicts} completed_turn={completed} manual_turn={manual_turn}"
    );
    core.shutdown().await;
    api.task.abort();
}
