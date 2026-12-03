//! Detached chat reads compare the stored model with a real lobby catalog after unlock.
//! The pinned Vibe and loopback model API persist one chat; the read never attaches or sends.
use super::*;

const GLM: &str = "zai-glm-5-3-flash";

async fn returned_catalog_without_glm(core: &crate::Core) -> Value {
    tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            let read = call(core, "config/read", json!({"refreshModelCatalog":true})).await;
            if read["config"]["models"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| row["source"] == "catalog")
                    && rows.iter().all(|row| row["alias"] != GLM)
            }) {
                return read;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .expect("returned catalog without GLM did not replace the old catalog in 50 seconds")
}

#[tokio::test]
async fn unlocked_detached_chat_projects_saved_model_against_missing_catalog_row() {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    for dir in [
        &work,
        &root.path().join("vibe-home"),
        &root.path().join("home"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let online = call(&core, "config/read", json!({"refreshModelCatalog":true})).await;
    assert_eq!(online["config"]["activeModelPinned"], true, "{online}");
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, "accept-edits").await;
    core.execute(
        crate::Origin::Ui,
        crate::Command::StartTurn {
            session_id: id.clone(),
            message: vec![json!({"type":"text","text":"Save the GLM chat."})],
            client_user_message_id: None,
        },
    )
    .await
    .unwrap();
    wait_completed(&core, &id).await;
    assert_eq!(api.wait_for(GLM).await["model"], GLM);
    keys.lock();
    core.shutdown().await;
    drop(keys);
    api.set_catalog(Some((false, false)));
    api.requests.lock().unwrap().clear();

    let fresh_keys = restarted_keys(root.path(), &api).await;
    fresh_keys
        .unlock(
            vw_vault::SecretString::new("unlockpick test password"),
            None,
        )
        .await
        .unwrap();
    let reopened = keyed_core(root.path(), &work, &fresh_keys).await;
    reopened.register_picked_folder(&work).unwrap();
    let lobby = returned_catalog_without_glm(&reopened).await;
    assert_eq!(lobby["config"]["activeModelPinned"], false, "{lobby}");
    assert!(!reopened.shared.channels.has_channel(&id));
    let session = detached_view(&reopened, &id).await;
    let read = call(&reopened, "runtime/read", json!({"sessionId":id})).await;
    assert!(!reopened.shared.channels.has_channel(&id));
    let config = &read["runtime"]["config"];
    assert_eq!(session["model"], GLM, "{session}");
    assert_eq!(config["activeModel"]["alias"], GLM, "{read}");
    assert_eq!(config["activeModelPinned"], true, "{read}");
    assert!(
        config["models"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| row["source"] == "catalog")
                && rows.iter().all(|row| row["alias"] != GLM)
        }),
        "{read}"
    );
    assert!(api.requests.lock().unwrap().is_empty());
    eprintln!(
        "DETACHED_MISSING_MODEL_PASS saved={GLM} pinned=true account_catalog=loaded saved_row=absent detached=true fake_turns_after_open=0"
    );
    reopened.shutdown().await;
    fresh_keys.shutdown().await;
    api.task.abort();
}

#[tokio::test]
async fn detached_project_alias_is_not_judged_unavailable_on_open() {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let project = work.join(".vibe");
    for dir in [
        &project,
        &root.path().join("vibe-home"),
        &root.path().join("home"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        root.path().join("vibe-home/config.toml"),
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'mistral-large-4-0'\n",
    )
    .unwrap();
    std::fs::write(
        project.join("config.toml"),
        "[[models]]\nalias = 'project-only'\nname = 'project-wire'\n\
         provider = 'mistral'\nthinking = 'high'\n",
    )
    .unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let id = defaultpin_restart_runtime_tests::new_chat(&core, &work, "accept-edits").await;
    let offered = call(&core, "runtime/read", json!({"sessionId":id})).await;
    assert!(
        offered["runtime"]["config"]["models"]
            .as_array()
            .is_some_and(|rows| { rows.iter().any(|row| row["alias"] == "project-only") }),
        "project model was not offered in the trusted chat: {offered}"
    );
    let picked = core
        .execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                session_id: id.clone(),
                model_alias: Some("project-only".into()),
                reasoning_effort: Some("high".into()),
                model_name: None,
                model_display_name: None,
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Reply { result, .. } = picked else {
        panic!("project model pick did not return a runtime");
    };
    assert_ne!(result["modelChoiceFallback"], true, "{result}");
    core.execute(
        crate::Origin::Ui,
        crate::Command::StartTurn {
            session_id: id.clone(),
            message: vec![json!({"type":"text","text":"Save the project model."})],
            client_user_message_id: None,
        },
    )
    .await
    .unwrap();
    wait_completed(&core, &id).await;
    assert_eq!(api.wait_for("project-wire").await["model"], "project-wire");
    keys.lock();
    core.shutdown().await;
    drop(keys);

    let fresh_keys = restarted_keys(root.path(), &api).await;
    fresh_keys
        .unlock(
            vw_vault::SecretString::new("unlockpick test password"),
            None,
        )
        .await
        .unwrap();
    let reopened = keyed_core(root.path(), &work, &fresh_keys).await;
    reopened.register_picked_folder(&work).unwrap();
    let read = call(&reopened, "runtime/read", json!({"sessionId":id})).await;
    assert!(!reopened.shared.channels.has_channel(&id));
    let config = &read["runtime"]["config"];
    let rows = config["models"].as_array().unwrap();
    let account_rows = rows.iter().any(|row| row["source"] == "catalog");
    let project_row = rows.iter().any(|row| row["alias"] == "project-only");
    // The folder read lists the account rows but not the project row, so absence proves nothing. The saved wire
    // name differs from the alias, which is what keeps the window from calling this model unavailable.
    assert!(account_rows, "{read}");
    assert_eq!(config["activeModelPinned"], true, "{read}");
    assert_eq!(config["activeModel"]["alias"], "project-only", "{read}");
    assert_eq!(config["activeModel"]["name"], "project-wire", "{read}");
    eprintln!(
        "PROJECT_ALIAS_OPEN_PASS saved=project-only wire=project-wire account_rows={account_rows} project_row={project_row} judged_by_window=no"
    );
    reopened.shutdown().await;
    fresh_keys.shutdown().await;
    api.task.abort();
}
