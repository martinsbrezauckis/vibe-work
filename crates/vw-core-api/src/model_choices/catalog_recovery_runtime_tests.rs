//! Closed catalog recovery with the real pinned Vibe and synthetic loopback credentials.
//! Called by the model-choice runtime suite; the app Core remains alive across the network outage.
use super::*;

#[tokio::test]
async fn closed_catalog_recovers_without_app_restart() {
    for policy in ["accept-edits", "auto-approve"] {
        recover(policy).await;
    }
}

#[allow(clippy::too_many_lines)] // One saved default crosses a closed port, recovery and two new chats.
async fn recover(policy: &str) {
    let api = LocalModelApi::start_with_catalog(true).await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let text = format!(
        "enable_telemetry = false\nenable_otel = false\nenable_connectors = false\n\
         enable_model_catalog = true\nactive_model = 'zai-glm-5-3-flash'\n\
         default_approval_policy = '{policy}'\n"
    );
    let config = root.path().join("vibe-home/config.toml");
    std::fs::write(&config, &text).unwrap();
    let keys = isolated_keys(root.path(), &api).await;
    api.set_offline();
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let offline = call(&core, "config/read", json!({})).await;
    assert_eq!(offline["config"]["activeModelPinned"], false, "{offline}");
    assert_eq!(
        offline["savedDefaultUnresolved"]["alias"],
        "zai-glm-5-3-flash"
    );
    let offline_retry = call(&core, "config/read", json!({"refreshModelCatalog":true})).await;
    assert_eq!(offline_retry["config"]["activeModelPinned"], false);
    assert!(matches!(
        &*core.shared.supervisor.state().borrow(),
        vw_supervisor::SupervisorState::Ready { generation: 1, .. }
    ));
    api.set_catalog(Some((true, false)));
    api.routes.lock().unwrap().clear();
    // This is the next Send's read. The same Core and key service stay alive.
    let (one, two) = tokio::join!(
        call(&core, "config/read", json!({"refreshModelCatalog":true})),
        call(&core, "config/read", json!({"refreshModelCatalog":true})),
    );
    for read in [one, two] {
        assert_eq!(read["config"]["activeModelPinned"], true, "{read}");
        assert_eq!(read["config"]["activeModel"]["alias"], "zai-glm-5-3-flash");
        assert!(read["savedDefaultUnresolved"].is_null(), "{read}");
    }
    assert!(
        matches!(
            &*core.shared.supervisor.state().borrow(),
            vw_supervisor::SupervisorState::Ready { generation: 1, .. }
        ),
        "same engine and app Core"
    );
    assert_eq!(std::fs::read_to_string(config).unwrap(), text);
    let first = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
    let second = defaultpin_restart_runtime_tests::new_chat(&core, &work, policy).await;
    let mut events = core.subscribe(None);
    for id in [&first, &second] {
        core.execute(
            crate::Origin::Ui,
            crate::Command::StartTurn {
                session_id: id.clone(),
                message: vec![json!({"type":"text","text":"Recovered saved default."})],
                client_user_message_id: None,
            },
        )
        .await
        .unwrap();
        wait_completed(&core, id).await;
        let runtime = call(&core, "runtime/read", json!({"sessionId":id})).await;
        assert_eq!(
            runtime["runtime"]["config"]["activeModel"]["alias"],
            "zai-glm-5-3-flash"
        );
    }
    let request = api.wait_for("zai-glm-5-3-flash").await;
    assert_eq!(request["model"], "zai-glm-5-3-flash");
    let notices = crate::refresh_notice_tests::drain_events(&mut events)
        .await
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                crate::CoreEvent::Alert {
                    kind: crate::AlertKind::ModelChoiceNotRestored,
                    ..
                }
            )
        })
        .collect::<Vec<_>>();
    assert!(notices.is_empty(), "{notices:?}");
    eprintln!(
        "CATALOG_RECOVERY_PASS policy={policy} catalog=closed_then_open same_core=true engine_generation=1 concurrent_reads=2 chats=2 saved_default=zai-glm-5-3-flash notice=none"
    );
    core.shutdown().await;
    keys.shutdown().await;
    api.task.abort();
}
