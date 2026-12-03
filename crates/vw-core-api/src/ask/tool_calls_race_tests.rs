//! A Session answer may finish after a call has read the person's rule.
use super::*;
use crate::feature_test_core::Fixture;

pub(super) static READY: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub(super) static CONTINUE: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[tokio::test]
async fn published_after_first_lookup_still_requires_person_ask() {
    let f = Fixture::new().await;
    let chat = "grant-race-fixture";
    f.load(chat, &f.root.join("project"), &[], true);
    let config = f.core.shared.instructions.own_home.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let input = json!({"command":"echo hi", "cwd":"/work"});
    let entry = json!({"detail":{"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":"mcp_vw.process_start", "input":input}}});
    let scope = super::super::grants::scope_of(&entry);
    f.core
        .shared
        .ask_grants
        .note_callback("pending", chat, chat, scope);
    let mut pending = f.core.shared.ask_grants.claim("pending").unwrap();
    capture_claimed_rule(&f.core.shared, &mut pending).await;
    std::fs::write(&config, "[tools.vw_process_start]\npermission='ask'\n").unwrap();
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move {
        person_policy::permission(&shared, chat, chat, "call", "process_start", &input).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), READY.notified())
        .await
        .unwrap();
    assert!(
        f.core
            .shared
            .ask_grants
            .keep(pending, AnsweredBy::Person, 1)
            .is_none()
    );
    CONTINUE.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !f.core.asks().is_empty(),
        "the stale grant must not waive Ask"
    );
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    task.abort();
    let _ = task.await;
    f.finish().await;
}
