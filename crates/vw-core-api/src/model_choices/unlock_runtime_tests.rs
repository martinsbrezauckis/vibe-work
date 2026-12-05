//! Real pinned Vibe unlock and Send regression with a controlled local model list and provider endpoint.
//! The parent module supplies the isolated Vibe launch; the key service and HTTP fixture hold no real credentials.
use super::*;
use std::fmt::Write as _;
use std::sync::atomic::Ordering;

#[path = "unlock_model_api_tests.rs"]
mod model_api;
use model_api::LocalModelApi;

#[path = "unconfirmed_start_runtime_tests.rs"]
mod unconfirmed_start_runtime_tests;

#[path = "catalog_recovery_runtime_tests.rs"]
mod catalog_recovery_runtime_tests;

#[path = "catalog_blackhole_runtime_tests.rs"]
mod catalog_blackhole_runtime_tests;

#[path = "catalog_missing_alias_runtime_tests.rs"]
mod catalog_missing_alias_runtime_tests;

#[path = "detached_model_notice_runtime_tests.rs"]
mod detached_model_notice_runtime_tests;

#[path = "offline_start_runtime_tests.rs"]
mod offline_start_runtime_tests;
#[path = "schedguard_runtime_tests.rs"]
mod schedguard_runtime_tests;

#[path = "permission_runtime_tests.rs"]
mod permission_runtime_tests;

const SAVED: &str = "unlockpick-local-saved";
const OTHER: &str = "unlockpick-local-other";
const TEST_KEY: &str = "unlockpick-test-key-0000000000000000";

#[path = "unlock_runtime_approval_fixture.rs"]
mod approval_fixture;

#[path = "defaultpin_restart_runtime_tests.rs"]
mod defaultpin_restart_runtime_tests;
#[path = "instruction_parked_gate_tests.rs"]
mod instruction_parked_gate_tests;
#[path = "unlock_catalog_runtime_tests.rs"]
mod unlock_catalog_runtime_tests;

fn key_config(root: &Path, api: &LocalModelApi) -> vw_keys::KeyServiceConfig {
    std::fs::create_dir_all(root).unwrap();
    let proxy = vw_keyproxy::ProxyConfig {
        upstreams: vw_keyproxy::Upstreams {
            api: api.base.clone(),
            console: api.base.clone(),
            chat: api.base.clone(),
        },
        ..vw_keyproxy::ProxyConfig::default()
    };
    vw_keys::KeyServiceConfig {
        managed_vault: None,
        vault: vw_vault::VaultConfig {
            location: vw_vault::location::VaultLocation::explicit(root.join("vault")),
            device_store: Arc::new(vw_vault::remember::MemoryDeviceStore::default()),
            kdf: vw_vault::KdfParams::default(),
            device_name: "unlockpick test".into(),
        },
        proxy,
        test_api_base: api.base.clone(),
        settings_path: root.join("keys.json"),
        existing: vw_keys::ExistingKeys {
            dotenv: root.join("missing.env"),
            keyring: Arc::new(vw_keys::existing::MemoryVibeKeyring::default()),
        },
    }
}

async fn isolated_keys_with_state(
    root: &Path,
    api: &LocalModelApi,
    keyed: bool,
) -> Arc<vw_keys::KeyService> {
    let keys = vw_keys::KeyService::start(key_config(root, api))
        .await
        .unwrap();
    keys.create_vault(vw_vault::SecretString::new("unlockpick test password"))
        .await
        .unwrap();
    if keyed {
        keys.store_key(vw_vault::SecretString::new(TEST_KEY))
            .await
            .unwrap();
    }
    keys
}

async fn isolated_keys(root: &Path, api: &LocalModelApi) -> Arc<vw_keys::KeyService> {
    isolated_keys_with_state(root, api, true).await
}

async fn restarted_keys(root: &Path, api: &LocalModelApi) -> Arc<vw_keys::KeyService> {
    vw_keys::KeyService::start(key_config(root, api))
        .await
        .unwrap()
}

async fn keyed_core(root: &Path, work: &Path, keys: &Arc<vw_keys::KeyService>) -> crate::Core {
    let mut supervisor = core_config(root, work);
    supervisor.extra_env.extend(keys.vibe_env());
    Box::pin(crate::Core::start(
        supervisor,
        keys.secret_provider(),
        NoPrompt,
        crate::CoreConfig {
            keys: Some(Arc::clone(keys)),
            sessions_dir: Some(root.join("sessions")),
            instructions: crate::InstructionsConfig {
                cli_home: Some(root.join("cli")),
            },
            ..crate::CoreConfig::default()
        },
    ))
    .await
    .unwrap()
}

fn write_local_rows(root: &Path, include_choices: bool, full_access: bool) {
    let mut config = String::from(
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = false\nactive_model = 'mistral-large-4-0'\n",
    );
    writeln!(
        config,
        "default_approval_policy = '{}'",
        if full_access {
            "auto-approve"
        } else {
            "accept-edits"
        }
    )
    .unwrap();
    if include_choices {
        for alias in [SAVED, OTHER] {
            write!(
                config,
                "[[models]]\nalias = '{alias}'\nname = '{alias}'\nprovider = 'mistral'\n\
                 max_context_length = 32768\nthinking_levels = ['off', 'low', 'high']\n"
            )
            .unwrap();
        }
    }
    std::fs::write(root.join("vibe-home/config.toml"), config).unwrap();
}

async fn offered(core: &crate::Core, id: &str, alias: &str) -> bool {
    let runtime = call(core, "runtime/read", json!({"sessionId":id})).await;
    runtime["runtime"]["config"]["models"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["alias"] == alias))
}

async fn wait_for_offer(core: &crate::Core, id: &str, api: &LocalModelApi) {
    // Subscribe before the first read: a catalog update between the read and the
    // subscription must still wake this waiter. The event is only a wake-up; the
    // actual offered model remains the completion condition.
    let mut events = core.subscribe(Some(id.to_owned()));
    // A saved chat may be detached: session/ready/wait requires an attached
    // server root. Its actual model offer is the readiness condition here.
    let offered_after_ready = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            if offered(core, id, SAVED).await {
                return;
            }
            events.next().await.expect("core ended before model offer");
        }
    })
    .await;
    if offered_after_ready.is_err() {
        let runtime = call(core, "runtime/read", json!({"sessionId":id})).await;
        let models: Vec<(Value, Value)> = runtime["runtime"]["config"]["models"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| (row["alias"].clone(), row["source"].clone()))
            .collect();
        let server_ready = matches!(
            &*core.shared.supervisor.state().borrow(),
            vw_supervisor::SupervisorState::Ready { .. }
        );
        panic!(
            "configured model absent: server_ready={server_ready} models(alias,source)={models:?} local routes={:?} redacted_stderr={:?}",
            api.routes.lock().unwrap(),
            core.status().server.stderr_tail
        );
    }
}

fn saved(root: &Path, id: &str) -> Value {
    let file: Value =
        serde_json::from_slice(&std::fs::read(root.join("sessions/model-choices.json")).unwrap())
            .unwrap();
    file["chats"][id].clone()
}

fn saved_bytes(root: &Path) -> Vec<u8> {
    std::fs::read(root.join("sessions/model-choices.json")).unwrap()
}

async fn detached_view(core: &crate::Core, id: &str) -> Value {
    let viewed = core
        .execute(
            crate::Origin::Ui,
            crate::Command::ViewSession {
                session_id: Some(id.into()),
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Session { snapshot, .. } = viewed else {
        panic!("detached view must read the stored session")
    };
    snapshot.state["session"].clone()
}

async fn wait_completed(core: &crate::Core, id: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let state = call(
                core,
                "session/read",
                json!({"sessionId":id,"history":{"limit":1},"turns":{"limit":1}}),
            )
            .await;
            let latest = state["state"]["turns"]
                .as_array()
                .and_then(|turns| turns.first());
            match latest.and_then(|turn| turn["status"].as_str()) {
                Some("completed") => return,
                Some("failed" | "interrupted") => panic!("local turn did not complete: {latest:?}"),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .unwrap();
}

// A previous turn can still be the latest result just after Send, and completion
// can precede the session becoming idle. Wait for this turn and for idle.
async fn wait_for_sent_turn(core: &crate::Core, id: &str, started: &crate::CommandResult) {
    let crate::CommandResult::Reply { result, .. } = started else {
        panic!("Send must return the started turn");
    };
    let expected = result["turn"]["id"].as_str().expect("started turn id");
    let mut events = core.subscribe(Some(id.to_owned()));
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(view) = core.shared.store.view(id) {
                let turn = view.state["turns"]
                    .as_array()
                    .and_then(|turns| turns.iter().find(|turn| turn["id"] == expected));
                match turn.and_then(|turn| turn["status"].as_str()) {
                    Some("completed") if view.state["session"]["status"]["type"] == "idle" => {
                        return;
                    }
                    Some("failed" | "interrupted") => {
                        panic!("sent turn did not complete: {turn:?}")
                    }
                    _ => {}
                }
            }
            events.next().await.expect("core ended before turn settled");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("turn {expected} did not complete and leave the session idle"));
}

/// Read Vibe's persisted checkpoint ids and destinations from the regular session endpoint.
async fn model_changes(core: &crate::Core, id: &str) -> Vec<Value> {
    let state = call(core, "session/read", json!({"sessionId":id})).await;
    state["state"]["history"]
        .as_array()
        .expect("session history")
        .iter()
        .filter(|entry| entry["kind"] == "model_change")
        .map(|entry| json!({"id":entry["id"],"details":entry["details"]}))
        .collect()
}

async fn pick_and_send(
    core: &crate::Core,
    api: &LocalModelApi,
    id: &str,
    model: &str,
    effort: &str,
) {
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            model_name: None,
            model_display_name: None,
            session_id: id.into(),
            model_alias: Some(model.into()),
            reasoning_effort: Some(effort.into()),
        },
    )
    .await
    .unwrap();
    send_and_check_model(core, api, id, model, effort).await;
}

async fn send_and_check_model(
    core: &crate::Core,
    api: &LocalModelApi,
    id: &str,
    model: &str,
    effort: &str,
) {
    api.requests.lock().unwrap().clear();
    let started = core
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: id.into(),
                message: vec![
                    json!({"type":"text","text":"Check this model on the local endpoint."}),
                ],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    let request = api
        .wait_request("the next streaming turn", |request| {
            request["stream"] == true
        })
        .await;
    assert_eq!(request["model"], model);
    let sent_effort = request["reasoning_effort"].as_str().unwrap_or("off");
    let sent_effort = if sent_effort == "none" {
        "off"
    } else {
        sent_effort
    };
    assert_eq!(sent_effort, effort);
    wait_for_sent_turn(core, id, &started).await;
}

#[tokio::test]
async fn pinned_remembered_choice_runs_after_locked_cold_reopen_and_unlock() {
    for policy in ["accept-edits", "auto-approve"] {
        for generic in [false, true] {
            locked_reopen_and_unlock(generic, policy).await;
        }
    }
}

#[allow(clippy::too_many_lines)] // Cold restart, unlock and a completed provider turn share one disposable setup.
async fn locked_reopen_and_unlock(generic: bool, policy: &str) {
    let api = LocalModelApi::start().await;
    let base = std::env::var_os("VW_TEST_ROOT").map_or_else(std::env::temp_dir, PathBuf::from);
    std::fs::create_dir_all(&base).unwrap();
    let root = tempfile::tempdir_in(base).unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    write_local_rows(root.path(), true, policy == "auto-approve");
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
    let active = call(&core, "runtime/read", json!({"sessionId":id})).await;
    assert_eq!(active["runtime"]["activeApprovalPolicy"]["name"], policy);
    wait_for_offer(&core, &id, &api).await;
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            model_name: None,
            model_display_name: None,
            session_id: id.clone(),
            model_alias: Some(SAVED.into()),
            reasoning_effort: Some("low".into()),
        },
    )
    .await
    .unwrap();
    let initial = saved(root.path(), &id);
    assert_eq!(initial["remembered"]["alias"], SAVED);
    assert_eq!(initial["remembered"]["effort"], "low");
    assert!(
        initial["remembered"]["provider_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
    );
    // A real turn confirms Vibe's session pin and clears pending. The local provider
    // returns a completed answer after capturing the request; no external model is called.
    let started = core
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"First local turn."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    let first = api.wait_for_model_request().await;
    assert_eq!(first["model"], SAVED, "{first}");
    assert_eq!(first["reasoning_effort"], "low", "{first}");
    assert!(api.authorized_saved.load(Ordering::Relaxed) >= 1);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if saved(root.path(), &id)["pending"].is_null() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    wait_for_sent_turn(&core, &id, &started).await;
    let initial_checkpoints = model_changes(&core, &id).await;
    assert!(
        initial_checkpoints.is_empty(),
        "the initial chat used its saved pick"
    );
    let default_model = "mistral-large-4-0";
    let settings = call(&core, "config/read", json!({})).await;
    let default_pick = &settings["config"]["activeModel"];
    assert_eq!(default_pick["alias"], default_model);
    let default_effort = default_pick["thinking"].as_str().unwrap();
    let default_id = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
    send_and_check_model(&core, &api, &default_id, default_model, default_effort).await;
    assert_eq!(model_changes(&core, &default_id).await, Vec::<Value>::new());
    api.requests.lock().unwrap().clear();
    api.authorized_saved.store(0, Ordering::Relaxed);
    let expected = saved(root.path(), &id);
    let expected_bytes = saved_bytes(root.path());
    keys.lock();
    core.shutdown().await;
    drop(keys);
    write_local_rows(root.path(), false, policy == "auto-approve");
    let keys = restarted_keys(root.path(), &api).await;
    assert!(!keys.speech_available());
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let detached_session = detached_view(&core, &id).await;
    let detached_runtime = call(&core, "runtime/read", json!({"sessionId":id})).await;
    let reopened = core
        .execute(
            crate::Origin::Ui,
            crate::Command::ResumeSession {
                session_id: id.clone(),
                agent_config: None,
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Session { snapshot, .. } = reopened else {
        panic!("expected resumed session")
    };
    assert_eq!(
        snapshot.state["session"]["model"], "mistral-large-4-0",
        "{snapshot:?}"
    );
    let active = call(&core, "runtime/read", json!({"sessionId":id})).await;
    assert_eq!(active["runtime"]["activeApprovalPolicy"]["name"], policy);
    assert!(
        !offered(&core, &id, SAVED).await,
        "locked cold reopen must lack the account row"
    );
    assert_eq!(saved(root.path(), &id), expected);
    assert_eq!(saved_bytes(root.path()), expected_bytes);
    keys.unlock(
        vw_vault::SecretString::new("unlockpick test password"),
        None,
    )
    .await
    .unwrap();
    write_local_rows(root.path(), true, policy == "auto-approve");
    call(
        &core,
        "config/reload",
        json!({"sessionId":id,"reloadRuntime":true}),
    )
    .await;
    wait_for_offer(&core, &id, &api).await;
    let (origin, command) = if generic {
        (
            crate::Origin::Ui,
            crate::Command::Call {
                method: "turn/start".into(),
                params: json!({"sessionId":id,"message":[{"type":"text","text":"Reply with OK."}]}),
                confirmation_token: None,
            },
        )
    } else {
        (
            crate::Origin::DebugApi,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"Reply with OK."})],
                client_user_message_id: None,
            },
        )
    };
    let started = core.execute(origin, command).await.unwrap();
    let request = api.wait_for_model_request().await;
    assert_eq!(request["model"], SAVED, "{request}");
    assert_eq!(request["reasoning_effort"], "low", "{request}");
    assert_eq!(detached_session["model"], SAVED, "{detached_session}");
    assert_eq!(
        detached_session["reasoningEffort"], "low",
        "{detached_session}"
    );
    assert_eq!(
        detached_runtime["runtime"]["config"]["activeModel"]["alias"], SAVED,
        "{detached_runtime}"
    );
    assert_eq!(
        detached_runtime["runtime"]["config"]["activeModel"]["thinking"], "low",
        "{detached_runtime}"
    );
    assert!(api.authorized_saved.load(Ordering::Relaxed) >= 1);
    wait_for_sent_turn(&core, &id, &started).await;
    let runtime = call(&core, "runtime/read", json!({"sessionId":id})).await;
    assert_eq!(
        runtime["runtime"]["config"]["activeModel"]["alias"], SAVED,
        "{runtime}"
    );
    assert_eq!(
        runtime["runtime"]["config"]["activeModel"]["thinking"], "low",
        "{runtime}"
    );
    assert_eq!(saved(root.path(), &id), expected);
    assert_eq!(saved_bytes(root.path()), expected_bytes);
    let resumed_checkpoints = model_changes(&core, &id).await;
    eprintln!(
        "COLD_REOPEN_MODEL_CHANGES policy={policy} generic={generic} first={initial_checkpoints:?} resumed={resumed_checkpoints:?}"
    );
    let (restored, earlier) = resumed_checkpoints
        .split_last()
        .expect("restore checkpoint");
    assert_eq!(
        restored["details"],
        json!({"model":SAVED,"matchesPreviousChoice":true}),
        "the first Send restored the choice already used by the preceding turn"
    );
    assert!(earlier.iter().all(|entry| {
        entry["details"] == json!({"model":SAVED,"previousReasoningEffort":"low"})
    }));
    pick_and_send(&core, &api, &id, SAVED, "low").await;
    assert_eq!(model_changes(&core, &id).await, resumed_checkpoints);
    pick_and_send(&core, &api, &id, default_model, "high").await;
    let changed = model_changes(&core, &id).await;
    assert_eq!(changed.len(), resumed_checkpoints.len() + 1);
    assert_eq!(
        changed.last().unwrap()["details"],
        json!({"model":default_model})
    );
    send_and_check_model(&core, &api, &default_id, default_model, default_effort).await;
    assert_eq!(model_changes(&core, &default_id).await, Vec::<Value>::new());
    eprintln!(
        "PINNED_UNLOCKPICK policy={policy} generic={generic} alias={SAVED} effort=low request={} same_pick=0 real_change=1 default_chat=0",
        request["model"]
    );
    core.shutdown().await;
    api.task.abort();
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // Both chats share one real Vibe instance and one disposable key transition.
async fn pinned_315_two_saved_chats_wait_for_new_key_then_send_their_own_choices() {
    let api = LocalModelApi::start().await;
    let base = std::env::var_os("VW_TEST_ROOT").map_or_else(std::env::temp_dir, PathBuf::from);
    std::fs::create_dir_all(&base).unwrap();
    let root = tempfile::tempdir_in(base).unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    write_local_rows(root.path(), true, true);
    let original_keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &original_keys).await;
    core.register_picked_folder(&work).unwrap();
    let mut chats = Vec::new();
    for (model, effort, policy) in [
        (SAVED, "low", "accept-edits"),
        (OTHER, "high", "auto-approve"),
    ] {
        let agent_config = if policy == "auto-approve" {
            json!({"cwd":work,"trustWorkspace":true})
        } else {
            json!({"cwd":work,"approvalPolicy":policy,"trustWorkspace":true})
        };
        let session = core
            .execute(
                crate::Origin::Ui,
                crate::Command::StartSession {
                    agent_config: Some(agent_config),
                },
            )
            .await
            .unwrap();
        let crate::CommandResult::Session { snapshot, .. } = session else {
            panic!("expected session")
        };
        let id = snapshot.session_id;
        let active = call(&core, "runtime/read", json!({"sessionId":id})).await;
        assert_eq!(active["runtime"]["activeApprovalPolicy"]["name"], policy);
        wait_for_offer(&core, &id, &api).await;
        core.execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                model_name: None,
                model_display_name: None,
                session_id: id.clone(),
                model_alias: Some(model.into()),
                reasoning_effort: Some(effort.into()),
            },
        )
        .await
        .unwrap();
        core.execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"First local turn."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
        let request = api.wait_for(model).await;
        assert_eq!(request["reasoning_effort"], effort, "{request}");
        wait_completed(&core, &id).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if saved(root.path(), &id)["pending"].is_null() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        chats.push((id, model, effort, policy));
    }
    let before: Vec<Value> = chats
        .iter()
        .map(|(id, _, _, _)| saved(root.path(), id))
        .collect();
    let before_bytes = saved_bytes(root.path());
    assert!(api.authorized_saved.load(Ordering::Relaxed) >= 1);
    assert!(api.authorized_other.load(Ordering::Relaxed) >= 1);
    core.shutdown().await;
    drop(original_keys);
    write_local_rows(root.path(), false, true);
    api.requests.lock().unwrap().clear();
    api.authorized_saved.store(0, Ordering::Relaxed);
    api.authorized_other.store(0, Ordering::Relaxed);

    // This vault is independent of the first and contains no credential until setup.
    let empty_keys = isolated_keys_with_state(&root.path().join("new-key"), &api, false).await;
    assert!(!empty_keys.speech_available());
    let core = keyed_core(root.path(), &work, &empty_keys).await;
    core.register_picked_folder(&work).unwrap();
    let mut detached = Vec::new();
    for (id, _, _, policy) in &chats {
        let view = detached_view(&core, id).await;
        let runtime = call(&core, "runtime/read", json!({"sessionId":id})).await;
        detached.push((view, runtime));
        let opened = core
            .execute(
                crate::Origin::Ui,
                crate::Command::ResumeSession {
                    session_id: id.clone(),
                    agent_config: None,
                },
            )
            .await
            .unwrap();
        let crate::CommandResult::Session { snapshot, .. } = opened else {
            panic!("expected session")
        };
        assert_eq!(
            snapshot.state["session"]["model"], "mistral-large-4-0",
            "{snapshot:?}"
        );
        let active = call(&core, "runtime/read", json!({"sessionId":id})).await;
        assert_eq!(active["runtime"]["activeApprovalPolicy"]["name"], *policy);
        let refusal = super::super::before(&core.shared, "turn/start", &json!({"sessionId":id}))
            .await
            .unwrap_err();
        assert!(refusal.message.contains("add a Mistral key"), "{refusal}");
    }
    assert!(api.requests.lock().unwrap().is_empty());
    empty_keys
        .store_key(vw_vault::SecretString::new(TEST_KEY))
        .await
        .unwrap();
    write_local_rows(root.path(), true, true);
    for (id, _, _, _) in &chats {
        call(
            &core,
            "config/reload",
            json!({"sessionId":id,"reloadRuntime":true}),
        )
        .await;
        wait_for_offer(&core, id, &api).await;
    }
    let ((first_id, _, _, _), (second_id, _, _, _)) = (&chats[0], &chats[1]);
    let (first, second) = tokio::join!(
        core.execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: first_id.clone(),
                message: vec![json!({"type":"text","text":"After adding key, first."})],
                client_user_message_id: None,
            }
        ),
        core.execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: second_id.clone(),
                message: vec![json!({"type":"text","text":"After adding key, second."})],
                client_user_message_id: None,
            }
        ),
    );
    first.unwrap();
    second.unwrap();
    for (index, (id, model, effort, policy)) in chats.iter().enumerate() {
        let request = api.wait_for(model).await;
        assert_eq!(request["model"], *model, "policy={policy}: {request}");
        assert_eq!(
            request["reasoning_effort"], *effort,
            "policy={policy}: {request}"
        );
        assert_eq!(saved(root.path(), id), before[index], "policy={policy}");
        assert_eq!(detached[index].0["model"], *model, "policy={policy}");
        assert_eq!(
            detached[index].0["reasoningEffort"], *effort,
            "policy={policy}"
        );
        assert_eq!(
            detached[index].1["runtime"]["config"]["activeModel"]["alias"], *model,
            "policy={policy}"
        );
        assert_eq!(
            detached[index].1["runtime"]["config"]["activeModel"]["thinking"], *effort,
            "policy={policy}"
        );
        wait_completed(&core, id).await;
    }
    assert!(api.authorized_saved.load(Ordering::Relaxed) >= 1);
    assert!(api.authorized_other.load(Ordering::Relaxed) >= 1);
    assert_eq!(saved_bytes(root.path()), before_bytes);
    eprintln!(
        "PINNED_315_UNLOCKPICK_TWO_CHATS no-key-add-key accept/full distinct-models-and-effort"
    );
    core.shutdown().await;
    api.task.abort();
}

#[path = "reopen_retired_runtime_tests.rs"]
mod reopen_retired_runtime_tests;

#[path = "reopen_schedule_runtime_tests.rs"]
mod reopen_schedule_runtime_tests;
