//! A parent grant does not represent a choice under a child's different rule sources.
use super::*;
use crate::feature_test_core::Fixture;

#[tokio::test]
async fn parent_session_choice_does_not_waive_child_project_ask() {
    let f = Fixture::new().await;
    let parent = f.root.join("parent-project");
    let child = f.root.join("child-project");
    f.load("parent", &parent, &[], true);
    f.load("child", &child, &[], true);
    for project in [&parent, &child] {
        std::fs::create_dir_all(project.join(".vibe")).unwrap();
        std::fs::write(project.join(".vibe/config.toml"), "").unwrap();
    }
    let input = json!({"command":"echo hi", "cwd":"/work"});
    let detail = json!({"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":"mcp_vw.process_start", "input":input}});
    let shared = f.core.shared.clone();
    let first =
        tokio::spawn(async move { approve(&shared, "parent", "parent", "initial", detail).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while open(&f.core.shared).is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let id = open(&f.core.shared)[0].callback_id.clone();
    std::fs::write(
        parent.join(".vibe/config.toml"),
        "[tools.vw_process_start]\npermission='ask'\n",
    )
    .unwrap();
    super::super::cards::answer_by(
        &f.core.shared,
        Origin::Ui,
        "parent".into(),
        id,
        json!({"type":"approval", "decision":{"type":"approve_for_session"}}),
        AnsweredBy::Person,
    )
    .await
    .unwrap();
    first.await.unwrap().unwrap();
    std::fs::write(
        child.join(".vibe/config.toml"),
        "[tools.vw_process_start]\npermission='ask'\n",
    )
    .unwrap();
    let shared = f.core.shared.clone();
    let second = tokio::spawn(async move {
        person_policy::permission(
            &shared,
            "parent",
            "child",
            "child-call",
            "process_start",
            &input,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while f.core.asks().is_empty() && !second.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !f.core.asks().is_empty(),
        "the child's rule needs its own card"
    );
    second.abort();
    let _ = second.await;
    f.finish().await;
}
