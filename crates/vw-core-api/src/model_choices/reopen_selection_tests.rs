//! Regression for a model pick before the chat has a runtime snapshot.
//! Reuses the isolated Core launcher; no provider request is made.
use super::*;

#[tokio::test]
async fn selected_missing_store_row_does_not_invent_thinking_off() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
    std::fs::create_dir_all(root.path().join("home")).unwrap();
    let core = start(root.path(), &work).await;
    let runtime = json!({"config":{"models":[{
        "alias":"mistral-large-4-0", "name":"mistral-large-4-0",
        "thinkingLevels":["low","medium","high"]
    }]}});
    let store_row_missing = core.shared.store.runtime("not-opened").is_none();
    let choose = |alias: &str, effort: Option<&str>| {
        let mut params = json!({"sessionId":"not-opened","modelAlias":alias});
        if let Some(effort) = effort {
            params["reasoningEffort"] = json!(effort);
        }
        crate::model_choices::live::selected(&core.shared, "config/model/write", &mut params)
            .unwrap()
    };
    let omitted = choose("mistral-large-4-0", None);
    let explicit_off = choose("mistral-large-4-0", Some("off"));
    let explicit_medium = choose("mistral-large-4-0", Some("medium"));
    let other_alias = choose("other-alias", None);
    core.shutdown().await;
    assert!(store_row_missing);
    assert!(
        crate::model_choices::restore::offered(&runtime, &omitted),
        "an omitted thinking level must not invent Off for a listed Large 4 row: {}",
        serde_json::to_value(&omitted).unwrap()
    );
    assert!(!crate::model_choices::restore::offered(
        &runtime,
        &explicit_off
    ));
    assert!(crate::model_choices::restore::offered(
        &runtime,
        &explicit_medium
    ));
    assert!(!crate::model_choices::restore::offered(
        &runtime,
        &other_alias
    ));
}
