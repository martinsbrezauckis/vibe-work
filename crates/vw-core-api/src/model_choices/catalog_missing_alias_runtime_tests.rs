//! A recovered account catalog without the saved default cannot confirm that default.
//! Uses the pinned Vibe with one loopback catalog that omits GLM; no real model request runs.
use super::*;

const GLM: &str = "zai-glm-5-3-flash";
const REFUSAL: &str = "Vibe Work could not confirm your saved default model yet. Choose a model for this chat, or restart Vibe Work. Your message is still here.";

#[tokio::test]
async fn recovered_catalog_without_saved_alias_keeps_default_unconfirmed() {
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
    api.set_offline();
    let core = keyed_core(root.path(), &work, &keys).await;
    core.register_picked_folder(&work).unwrap();
    let offline = call(&core, "config/read", json!({})).await;
    assert_eq!(offline["config"]["activeModelPinned"], false, "{offline}");
    assert_eq!(offline["savedDefaultUnresolved"]["alias"], GLM);

    api.set_catalog(Some((false, false)));
    api.routes.lock().unwrap().clear();
    // Native catalog retry can wait through its first backoff. Observe real catalog rows,
    // rather than declaring success from a still-empty local-only read.
    let recovered = tokio::time::timeout(Duration::from_secs(50), async {
        loop {
            let read = call(&core, "config/read", json!({"refreshModelCatalog":true})).await;
            if read["config"]["models"]
                .as_array()
                .is_some_and(|models| models.iter().any(|model| model["source"] == "catalog"))
            {
                return read;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .expect("returned catalog was not fetched within 50 seconds");
    let rows = recovered["config"]["models"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["source"] == "catalog"));
    assert!(rows.iter().all(|row| row["alias"] != GLM), "{recovered}");
    assert_eq!(
        recovered["config"]["activeModelPinned"], false,
        "{recovered}"
    );
    assert_eq!(recovered["savedDefaultUnresolved"]["alias"], GLM);
    assert!(
        api.routes
            .lock()
            .unwrap()
            .iter()
            .any(|route| { route.starts_with("GET /v1/model-catalog?") })
    );

    let before = call(&core, "session/list", json!({})).await;
    let mut events = core.subscribe(None);
    let refused = core
        .execute(
            crate::Origin::DebugApi,
            crate::Command::StartSession {
                agent_config: Some(json!({"cwd":work,"trustWorkspace":true})),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused.message, REFUSAL);
    assert_eq!(
        call(&core, "session/list", json!({})).await["items"],
        before["items"]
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
    assert!(api.requests.lock().unwrap().is_empty());
    eprintln!(
        "MISSING_DEFAULT_ALIAS_PASS account_rows={} saved={GLM} pinned=false debug_start=refused fake_turns=0",
        rows.len()
    );
    core.shutdown().await;
    keys.shutdown().await;
    api.task.abort();
}
