//! A migrated saved choice keeps its explicit level and clears its obsolete warning before Send.
//! Uses the pinned Vibe with a synthetic loopback catalog and completion server.
use super::*;

async fn restarted_unlocked_keys(root: &Path, api: &LocalModelApi) -> Arc<vw_keys::KeyService> {
    let keys = restarted_keys(root, api).await;
    keys.unlock(
        vw_vault::SecretString::new("unlockpick test password"),
        None,
    )
    .await
    .unwrap();
    keys
}

/// The retired app-owned alias and the catalog alias name the same Large 4 model. A real Vibe
/// reopen must not carry the old alias's unavailable warning after Core restores that identity.
#[tokio::test]
#[allow(clippy::too_many_lines)] // Seed, migration, reopen and Send must share one pinned runtime fixture.
async fn retired_large_4_reopen_clears_stale_vibe_warning_before_send() {
    const OWN_ROW: &str = "active_model = 'large-4'\n\n[[models]]\n\
        name = 'mistral-large-4'\nprovider = 'mistral'\nalias = 'large-4'\n\
        display_name = 'Mistral Large 4'\nsupports_images = true\n\
        max_context_length = 1048576\nmax_output_tokens = 262144\n\
        thinking_levels = ['low', 'medium', 'high']\nthinking = 'high'\n";
    let api = LocalModelApi::start_with_large_4_medium_catalog().await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let config = root.path().join("vibe-home/config.toml");
    let base = "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
        enable_model_catalog = true\ndefault_approval_policy = 'accept-edits'\n";
    std::fs::write(&config, format!("{base}{OWN_ROW}")).unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let before = keyed_core(root.path(), &work, &keys).await;
    before.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&before, &work, "accept-edits").await;
    call(&before, "session/ready/wait", json!({"sessionId":id})).await;
    before
        .execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                session_id: id.clone(),
                model_alias: Some("large-4".into()),
                reasoning_effort: Some("medium".into()),
                model_name: None,
                model_display_name: None,
            },
        )
        .await
        .unwrap();
    before
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"Save retired Large 4."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    wait_completed(&before, &id).await;
    let initial = call(&before, "runtime/read", json!({"sessionId":id})).await;
    assert_eq!(
        initial["runtime"]["config"]["activeModel"]["alias"],
        "large-4"
    );
    assert_eq!(
        initial["runtime"]["config"]["activeModel"]["thinking"],
        "medium"
    );
    before.shutdown().await;
    keys.shutdown().await;
    let keys = restarted_unlocked_keys(root.path(), &api).await;

    // The app row disappears. CheckDefaultModel maps its old Settings default to the catalog row;
    // the person then chooses a different Settings default, so this chat must preserve its pin.
    std::fs::write(&config, format!("active_model = 'large-4'\n{base}")).unwrap();
    api.requests.lock().unwrap().clear();
    let after = keyed_core(root.path(), &work, &keys).await;
    after.register_picked_folder(&work).unwrap();
    let catalog = call(&after, "config/read", json!({"refreshModelCatalog":true})).await;
    assert!(
        catalog["config"]["models"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["alias"] == "zai-glm-5-3-flash")),
        "the catalog was not ready: {catalog}"
    );
    let checked = after
        .execute(crate::Origin::Ui, crate::Command::CheckDefaultModel {})
        .await
        .unwrap();
    let crate::CommandResult::Reply { result, .. } = checked else {
        panic!("default check did not answer")
    };
    assert!(result["gone"].is_null(), "{result}");
    let checked_config: toml::Table = std::fs::read_to_string(&config).unwrap().parse().unwrap();
    assert_eq!(
        checked_config["active_model"].as_str(),
        Some("mistral-large-4-0")
    );
    after
        .execute(
            crate::Origin::Ui,
            crate::Command::SetDefaultModel {
                model_alias: "zai-glm-5-3-flash".into(),
            },
        )
        .await
        .unwrap();
    let lobby = call(&after, "config/read", json!({})).await;
    assert_eq!(lobby["config"]["activeModel"]["alias"], "zai-glm-5-3-flash");
    let mut events = after.subscribe(Some(id.clone()));
    let resumed = after
        .execute(
            crate::Origin::Ui,
            crate::Command::ResumeSession {
                session_id: id.clone(),
                agent_config: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(resumed, crate::CommandResult::Session { .. }));
    let reopened = call(&after, "runtime/read", json!({"sessionId":id})).await;
    let warnings = reopened["runtime"]["config"]["validationWarnings"].clone();
    eprintln!("LEGACY_LARGE4_PRE_SEND warnings={warnings}");
    assert_eq!(
        reopened["runtime"]["config"]["activeModel"]["alias"], "mistral-large-4-0",
        "{reopened}"
    );
    assert_eq!(
        reopened["runtime"]["config"]["activeModel"]["thinking"], "medium",
        "{reopened}"
    );
    assert!(
        warnings
            .as_array()
            .is_none_or(|rows| rows.iter().all(|warning| {
                !warning
                    .as_str()
                    .unwrap_or_default()
                    .contains("Model 'large-4' is not available")
            })),
        "stale warning before Send: {warnings}"
    );
    after
        .execute(
            crate::Origin::DebugApi,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"Use retained Large 4."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    // A read can still see the prior completed turn immediately after the new Send is accepted.
    let actual = api.wait_for("mistral-large-4-0").await;
    assert_eq!(actual["stream"], true, "{actual}");
    wait_completed(&after, &id).await;
    let sent: Vec<_> = api
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["stream"] == true)
        .map(|request| json!({"model":request["model"],"effort":request["reasoning_effort"]}))
        .collect();
    assert!(
        !sent.is_empty()
            && sent.iter().all(|request| {
                request["model"] == "mistral-large-4-0" && request["effort"] == "medium"
            }),
        "{sent:?}"
    );
    let mut alerts = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(800), events.next()).await
    {
        if let crate::CoreEvent::Alert { message, .. } = event {
            alerts.push(message);
        }
    }
    eprintln!("LEGACY_LARGE4_REOPEN pre_send_warnings={warnings} sent={sent:?} alerts={alerts:?}");
    assert!(alerts.is_empty(), "false reopen or Send notice: {alerts:?}");
    after.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn cold_restart_public_read_keeps_the_unsent_model_and_thinking_pick() {
    for policy in ["accept-edits", "auto-approve"] {
        cold_restart_public_read(policy).await;
    }
}

#[allow(clippy::too_many_lines)] // The public read follows a durable old turn and a newer saved pick across restart.
async fn cold_restart_public_read(policy: &str) {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    for folder in [
        &work,
        &root.path().join("vibe-home"),
        &root.path().join("home"),
    ] {
        std::fs::create_dir_all(folder).unwrap();
    }
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        format!(
            "enable_telemetry=false\nenable_otel=false\nenable_connectors=false\n\
         enable_model_catalog=true\nactive_model='mistral-large-4-0'\n\
         default_approval_policy='{policy}'\n"
        ),
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let before = keyed_core(root.path(), &work, &keys).await;
    before.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&before, &work, policy).await;
    before
        .execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"Save the older turn."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
    wait_completed(&before, &id).await;
    before
        .execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                session_id: id.clone(),
                model_alias: Some("zai-glm-5-3-flash".into()),
                reasoning_effort: Some("low".into()),
                model_name: None,
                model_display_name: None,
            },
        )
        .await
        .unwrap();
    before.shutdown().await;
    keys.shutdown().await;
    let saved_before = std::fs::read(root.path().join("sessions/model-choices.json")).unwrap();
    api.requests.lock().unwrap().clear();
    let keys = restarted_unlocked_keys(root.path(), &api).await;
    let after = keyed_core(root.path(), &work, &keys).await;
    after.register_picked_folder(&work).unwrap();
    assert!(after.shared.store.runtime(&id).is_none());
    after
        .execute(
            crate::Origin::Ui,
            crate::Command::ListSessions {
                limit: None,
                cursor: None,
                include_archived: None,
            },
        )
        .await
        .unwrap();
    after
        .execute(
            crate::Origin::Ui,
            crate::Command::RefreshSession {
                session_id: id.clone(),
            },
        )
        .await
        .unwrap();
    let read = after
        .execute(
            crate::Origin::Ui,
            crate::Command::ReadSession {
                session_id: id.clone(),
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Session { snapshot, .. } = read else {
        panic!("expected the saved chat")
    };
    eprintln!(
        "COLD_READ_SNAPSHOT policy={policy} model={} thinking={} cached={}",
        snapshot.state["session"]["model"],
        snapshot.state["session"]["reasoningEffort"],
        after.shared.store.runtime(&id).is_some()
    );
    for _ in 0..2 {
        let runtime = call(&after, "runtime/read", json!({"sessionId":id})).await;
        assert_eq!(
            runtime["runtime"]["config"]["activeModel"]["alias"], "zai-glm-5-3-flash",
            "{runtime}"
        );
        assert_eq!(
            runtime["runtime"]["config"]["activeModel"]["thinking"], "low",
            "{runtime}"
        );
    }
    assert!(!after.shared.channels.has_channel(&id));
    assert_eq!(
        std::fs::read(root.path().join("sessions/model-choices.json")).unwrap(),
        saved_before
    );
    assert!(
        api.requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request["stream"] != true)
    );
    eprintln!(
        "COLD_PUBLIC_READ_PASS policy={policy} saved_model_and_thinking=true resumes=0 streamed_turns=0"
    );
    after.shutdown().await;
    keys.shutdown().await;
    api.task.abort();
}
