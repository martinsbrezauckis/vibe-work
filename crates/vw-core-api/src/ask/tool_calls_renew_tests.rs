//! Renewal of identical session cards and competing answers.
use super::*;
use crate::feature_test_core::Fixture;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) static PAUSE: AtomicBool = AtomicBool::new(false);
pub(super) static READY: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub(super) static CONTINUE: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn answer() -> Value {
    json!({"type":"approval", "decision":{"type":"approve_for_session"}})
}

fn pending_ids(shared: &Shared) -> (String, String) {
    let records = lock(calls(shared).unwrap());
    let id = |call: &str| {
        records
            .iter()
            .find(|record| record.entry["vwSourceCallId"] == call)
            .unwrap()
            .entry["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    (id("first"), id("second"))
}

#[tokio::test]
async fn renewed_app_choice_survives_refused_competitor() {
    let f = Fixture::new().await;
    f.load("renew", &f.root.join("project"), &[], true);
    let other = f.root.join("other-project");
    f.load("wrong-session", &other, &[], true);
    std::fs::create_dir_all(other.join(".vibe")).unwrap();
    std::fs::write(
        other.join(".vibe/config.toml"),
        "[tools.vw_process_start]\npermission='never'\n",
    )
    .unwrap();
    let config = f.core.shared.instructions.own_home.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let args = json!({"command":"echo hi", "cwd":"/work"});
    let detail = json!({"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":"mcp_vw.process_start", "input":args}});
    let first = tokio::spawn({
        let shared = f.core.shared.clone();
        let detail = detail.clone();
        async move { approve(&shared, "renew", "renew", "first", detail).await }
    });
    let second = tokio::spawn({
        let shared = f.core.shared.clone();
        async move { approve(&shared, "renew", "renew", "second", detail).await }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while open(&f.core.shared).len() < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (first_id, second_id) = pending_ids(&f.core.shared);
    super::super::cards::answer_by(
        &f.core.shared,
        Origin::Ui,
        "renew".into(),
        first_id,
        answer(),
        AnsweredBy::Person,
    )
    .await
    .unwrap();
    first.await.unwrap().unwrap();
    std::fs::write(&config, "[tools.vw_process_start]\npermission='ask'\n").unwrap();
    PAUSE.store(true, Ordering::SeqCst);
    let winner = tokio::spawn({
        let shared = f.core.shared.clone();
        let id = second_id.clone();
        async move {
            super::super::cards::answer_by(
                &shared,
                Origin::Ui,
                "renew".into(),
                id,
                answer(),
                AnsweredBy::Person,
            )
            .await
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), READY.notified())
        .await
        .unwrap();
    let refused = super::super::cards::answer_by(
        &f.core.shared,
        Origin::Ui,
        "wrong-session".into(),
        second_id,
        answer(),
        AnsweredBy::Person,
    )
    .await;
    assert!(refused.is_err());
    CONTINUE.notify_one();
    winner.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        person_policy::permission(
            &f.core.shared,
            "renew",
            "renew",
            "later",
            "process_start",
            &args,
        ),
    )
    .await;
    assert_eq!(
        result.unwrap(),
        Ok(true),
        "the later Session choice must still cover the call"
    );
    f.finish().await;
}
