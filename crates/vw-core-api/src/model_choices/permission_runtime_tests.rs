//! Pinned Vibe checks for the permission migration's model persistence and Retry boundaries.
//! Uses the parent disposable vault, real server and loopback model endpoint; never uses a real key.
use super::*;

fn directories(root: &Path) -> PathBuf {
    let work = root.join("work");
    for path in [&work, &root.join("vibe-home"), &root.join("home")] {
        std::fs::create_dir_all(path).unwrap();
    }
    work
}

#[tokio::test]
async fn pinned_315_locked_model_check_preserves_models_and_does_not_write_access_default() {
    for policy in [
        None,
        Some("ask"),
        Some("accept-edits"),
        Some("auto-approve"),
    ] {
        locked_model_check(policy).await;
    }
}

async fn locked_model_check(policy: Option<&str>) {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = directories(root.path());
    let config = root.path().join("vibe-home/config.toml");
    let mut original = String::from(
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\n",
    );
    if let Some(policy) = policy {
        writeln!(original, "default_approval_policy = '{policy}'").unwrap();
    }
    std::fs::write(&config, &original).unwrap();
    let choices = root.path().join("sessions/model-choices.json");
    std::fs::create_dir_all(choices.parent().unwrap()).unwrap();
    let saved = json!({"version":1,"chats":{"saved-chat":{"remembered":{
        "alias":SAVED,"name":SAVED,"effort":"low","provider":"mistral",
        "provider_key":"fixture"}}}})
    .to_string();
    std::fs::write(&choices, &saved).unwrap();
    drop(isolated_keys(root.path(), &api).await);
    let keys = restarted_keys(root.path(), &api).await;
    assert!(!keys.speech_available());
    let core = keyed_core(root.path(), &work, &keys).await;
    let after_start = std::fs::read_to_string(&config).unwrap();
    let mut expected: toml::Table = original.parse().unwrap();
    expected.insert(
        "default_approval_policy".into(),
        toml::Value::String(
            if policy == Some("auto-approve") {
                "auto-approve"
            } else {
                "accept-edits"
            }
            .into(),
        ),
    );
    assert_eq!(after_start.parse::<toml::Table>().unwrap(), expected);
    if matches!(policy, Some("accept-edits" | "auto-approve")) {
        assert_eq!(after_start, original, "current modes need no startup write");
    }
    assert_eq!(std::fs::read_to_string(&choices).unwrap(), saved);
    for _ in 0..2 {
        let reply = core
            .execute(crate::Origin::Ui, crate::Command::CheckDefaultModel {})
            .await
            .unwrap();
        let crate::CommandResult::Reply { result, .. } = reply else {
            panic!("model-check reply")
        };
        assert_eq!(result["gone"], Value::Null, "{result}");
        assert_eq!(std::fs::read_to_string(&config).unwrap(), after_start);
        assert_eq!(std::fs::read_to_string(&choices).unwrap(), saved);
        assert!(!keys.speech_available());
    }
    // Separate the writers: a retired/missing key supplied after startup stays untouched by the check.
    std::fs::write(&config, &original).unwrap();
    core.execute(crate::Origin::Ui, crate::Command::CheckDefaultModel {})
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    assert_eq!(std::fs::read_to_string(&choices).unwrap(), saved);
    eprintln!(
        "PINNED_315_LOCKED_MODEL_CHECK policy={policy:?} startup_only=true model_keys=unchanged saved_choices=unchanged"
    );
    core.shutdown().await;
    api.task.abort();
}

async fn failed_turn(core: &crate::Core, id: &str) -> String {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let read = call(
                core,
                "session/read",
                json!({"sessionId":id,"turns":{"limit":1}}),
            )
            .await;
            if let Some(turn) = read["state"]["turns"]
                .as_array()
                .and_then(|all| all.first())
                && turn["status"] == "failed"
            {
                assert_eq!(turn["retryable"], true, "{turn}");
                assert_eq!(turn["error"]["code"], "backend_error", "{turn}");
                return turn["id"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the controlled HTTP 503 must fail the first turn"))
}

#[tokio::test]
async fn pinned_315_retry_replays_saved_model_and_thinking_in_both_access_modes() {
    for policy in ["accept-edits", "auto-approve"] {
        retry_saved_choice(policy).await;
    }
}

async fn use_other_runtime_choice(core: &crate::Core, id: &str) {
    // Simulate Vibe resuming on the Settings choice without changing Core's durable chat pick.
    let changed = core
        .shared
        .gate
        .call(
            "config/model/write",
            json!({
                "sessionId":id,"sessionOnly":true,"modelAlias":OTHER,"reasoningEffort":"high",
            }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        changed.result["runtime"]["config"]["activeModel"]["alias"],
        OTHER
    );
    assert_eq!(
        changed.result["runtime"]["config"]["activeModel"]["thinking"],
        "high"
    );
}

async fn wait_retry_completed(core: &crate::Core, id: &str, retry_id: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let state = call(
                core,
                "session/read",
                json!({"sessionId":id,"turns":{"limit":2}}),
            )
            .await;
            let turn = state["state"]["turns"]
                .as_array()
                .and_then(|turns| turns.iter().find(|turn| turn["id"] == retry_id));
            match turn.and_then(|turn| turn["status"].as_str()) {
                Some("completed") => return,
                Some("failed" | "interrupted") => panic!("retry turn did not complete: {turn:?}"),
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("retry {retry_id} must complete"));
}

async fn retry_saved_choice(policy: &str) {
    let api = LocalModelApi::start().await;
    let root = tempfile::tempdir().unwrap();
    let work = directories(root.path());
    write_local_rows(root.path(), true, policy == "auto-approve");
    let config = root.path().join("vibe-home/config.toml");
    let original = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        &config,
        format!("api_retry_max_elapsed_time = 0\n{original}"),
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
    wait_for_offer(&core, &id, &api).await;
    core.execute(
        crate::Origin::Ui,
        crate::Command::PickModel {
            session_id: id.clone(),
            model_alias: Some(SAVED.into()),
            model_name: None,
            model_display_name: None,
            reasoning_effort: Some("low".into()),
        },
    )
    .await
    .unwrap();
    core.execute(
        crate::Origin::Ui,
        crate::Command::StartTurn {
            session_id: id.clone(),
            message: vec![json!({"type":"text","text":"retry-controlled-failure"})],
            client_user_message_id: None,
        },
    )
    .await
    .unwrap();
    let failed = failed_turn(&core, &id).await;
    let before = saved(root.path(), &id);
    assert_eq!(before["remembered"]["alias"], SAVED);
    assert_eq!(before["remembered"]["effort"], "low");
    use_other_runtime_choice(&core, &id).await;
    assert_eq!(saved(root.path(), &id), before);
    let retry = call(
        &core,
        "turn/retry",
        json!({
            "sessionId":id,"expectedTurnId":failed,"idempotencyKey":"controlled-retry",
        }),
    )
    .await;
    assert_eq!(retry["turn"]["sessionId"], id);
    let retry_id = retry["turn"]["id"].as_str().unwrap();
    assert_ne!(retry_id, failed);
    wait_retry_completed(&core, &id, retry_id).await;
    let requests: Vec<_> = api
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["stream"] == true)
        .cloned()
        .collect();
    assert_eq!(
        requests.len(),
        2,
        "only the replayed turn may call the provider: {requests:?}"
    );
    assert_eq!(requests[0]["model"], SAVED, "{requests:?}");
    assert_eq!(requests[0]["reasoning_effort"], "low", "{requests:?}");
    assert_eq!(requests[1]["model"], SAVED, "{requests:?}");
    assert_eq!(requests[1]["reasoning_effort"], "low", "{requests:?}");
    let runtime = call(&core, "runtime/read", json!({"sessionId":id})).await;
    assert_eq!(runtime["runtime"]["activeApprovalPolicy"]["name"], policy);
    assert_eq!(runtime["runtime"]["config"]["activeModel"]["alias"], SAVED);
    assert_eq!(
        runtime["runtime"]["config"]["activeModel"]["thinking"],
        "low"
    );
    assert_eq!(saved(root.path(), &id)["remembered"], before["remembered"]);
    eprintln!(
        "PINNED_315_RETRY policy={policy} failed_http=503 runtime_before=other/high provider_after=saved/low"
    );
    core.shutdown().await;
    api.task.abort();
}
