//! Unnamed external chat starts refuse an unconfirmed saved default before creating a fallback chat.
//! Uses the real pinned Vibe with a closed loopback catalog and synthetic credentials; no model request runs.
use super::*;

const REFUSAL: &str = "Vibe Work could not confirm your saved default model yet. Choose a model for this chat, or restart Vibe Work. Your message is still here.";

#[tokio::test]
async fn unnamed_external_starts_refuse_an_unconfirmed_default_without_a_chat_or_notice() {
    for policy in ["ask", "accept-edits", "auto-approve"] {
        refused_start(policy).await;
    }
}

async fn refused_start(policy: &str) {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), policy);
    let keys = isolated_keys(root.path(), &api).await;
    api.set_offline();
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let offline = call(&core, "config/read", json!({})).await;
    assert_eq!(offline["config"]["activeModelPinned"], false);
    let before = call(&core, "session/list", json!({})).await;
    let mut events = core.subscribe(None);
    for config in [
        None,
        Some(Value::Null),
        Some(json!({})),
        Some(json!({"cwd":work,"trustWorkspace":true})),
    ] {
        let empty = config.as_ref().is_some_and(Value::is_null);
        let error = core
            .execute(
                crate::Origin::DebugApi,
                crate::Command::StartSession {
                    agent_config: config,
                },
            )
            .await
            .unwrap_err();
        // An empty (null) agent config passes the gate in every access mode, like an absent or empty-object one.
        assert_eq!(
            error.message, REFUSAL,
            "policy={policy} explicit_null={empty}: {error:?}"
        );
    }
    let error = core
        .execute(
            crate::Origin::DebugApi,
            crate::Command::Call {
                method: "session/start".into(),
                params: json!({"agentConfig":{"cwd":work,"trustWorkspace":true}}),
                confirmation_token: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.message, REFUSAL);
    refused_together(&core, &work).await;
    let after = call(&core, "session/list", json!({})).await;
    assert_eq!(
        after["items"], before["items"],
        "a refused start created a chat"
    );
    let notices = crate::refresh_notice_tests::drain_events(&mut events).await;
    assert!(
        !notices.iter().any(|event| matches!(
            event,
            crate::CoreEvent::Alert {
                kind: crate::AlertKind::ModelChoiceNotRestored,
                ..
            }
        )),
        "{notices:?}"
    );
    api.set_catalog(Some((true, false)));
    api.routes.lock().unwrap().clear();
    let result = core
        .execute(
            crate::Origin::DebugApi,
            crate::Command::StartSession {
                agent_config: Some(json!({"cwd":work,"trustWorkspace":true})),
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Session { snapshot, .. } = result else {
        panic!("expected a new chat after catalog recovery");
    };
    let read = call(
        &core,
        "runtime/read",
        json!({"sessionId":snapshot.session_id}),
    )
    .await;
    assert_eq!(
        read["runtime"]["config"]["activeModel"]["alias"],
        "zai-glm-5-3-flash"
    );
    assert!(api.requests.lock().unwrap().is_empty());
    eprintln!(
        "UNCONFIRMED_START_PASS policy={policy} blocked_forms=7 created=0 missing_model_notice=none recovered_start=true"
    );
    core.shutdown().await;
    keys.shutdown().await;
    api.task.abort();
}

async fn refused_together(core: &crate::Core, work: &Path) {
    let command = crate::Command::StartSession {
        agent_config: Some(json!({"cwd":work,"trustWorkspace":true})),
    };
    let (one, two) = tokio::join!(
        core.execute(crate::Origin::DebugApi, command.clone()),
        core.execute(crate::Origin::DebugApi, command),
    );
    for result in [one, two] {
        assert_eq!(result.unwrap_err().message, REFUSAL);
    }
}

#[tokio::test]
async fn unconfirmed_default_allows_an_explicit_offered_chat_pick() {
    let api = LocalModelApi::start_with_catalog(false).await;
    let root = tempfile::tempdir().unwrap();
    let work = workspace(root.path(), "accept-edits");
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let initial = call(&core, "config/read", json!({})).await;
    assert_eq!(initial["config"]["activeModelPinned"], false);
    let mut events = core.subscribe(None);
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, "accept-edits").await;
    let runtime = call(&core, "runtime/read", json!({"sessionId":id})).await;
    let alias = runtime["runtime"]["config"]["activeModel"]["alias"]
        .as_str()
        .unwrap();
    let name = runtime["runtime"]["config"]["activeModel"]["name"]
        .as_str()
        .unwrap();
    let picked = core
        .execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                session_id: id.clone(),
                model_alias: Some(alias.into()),
                reasoning_effort: None,
                model_name: None,
                model_display_name: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(picked, crate::CommandResult::Reply { .. }));
    core.execute(
        crate::Origin::Ui,
        crate::Command::StartTurn {
            session_id: id.clone(),
            message: vec![json!({"type":"text","text":"Use the model I chose."})],
            client_user_message_id: None,
        },
    )
    .await
    .unwrap();
    wait_completed(&core, &id).await;
    assert_eq!(api.wait_for(name).await["model"], name);
    let notices = crate::refresh_notice_tests::drain_events(&mut events).await;
    assert!(
        !notices.iter().any(|event| match event {
            crate::CoreEvent::Alert {
                kind: crate::AlertKind::ModelChoiceNotRestored,
                ..
            } => true,
            crate::CoreEvent::Change {
                change: crate::SessionChange::Notice { params, .. },
                ..
            } => params.to_string().contains("is not available"),
            _ => false,
        }),
        "explicitly offered model showed an unavailable notice: {notices:?}"
    );
    eprintln!(
        "EXPLICIT_PICK_PASS saved_default=unconfirmed chosen_alias={alias} provider_model={name} fake_turn=completed unavailable_notice=none"
    );
    core.shutdown().await;
    keys.shutdown().await;
    api.task.abort();
}

fn workspace(root: &Path, policy: &str) -> PathBuf {
    let work = root.join("work");
    for dir in [&work, &root.join("vibe-home"), &root.join("home")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(root.join("vibe-home/config.toml"), format!(
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\ndefault_approval_policy = '{policy}'\n"
    )).unwrap();
    work
}
