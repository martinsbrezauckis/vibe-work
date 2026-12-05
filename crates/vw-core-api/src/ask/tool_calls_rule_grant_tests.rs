//! Session grants and changes to the person's tool rules.
use super::*;
use crate::feature_test_core::Fixture;

const TOOL: &str = "mcp_vw.process_start";
pub(super) static RECEIPT_READY: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub(super) static RECEIPT_CONTINUE: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn assert_once_notice(
    shared: &Shared,
    id: &str,
    events: &mut tokio::sync::broadcast::Receiver<CoreEvent>,
    message: &str,
) {
    let record = shared.asks.outcome(&format!("callback:{id}")).unwrap();
    assert_eq!(
        record.outcome,
        super::super::allowed(AnsweredBy::Person, Scope::Once)
    );
    assert!(
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
        CoreEvent::Change { change: crate::event::SessionChange::Notice { method, params, .. }, .. }
        if method == "warning" && params["warning"]["message"] == message))
    );
}

fn args() -> Value {
    json!({"command":"echo hi", "cwd":"/work"})
}

async fn keep(shared: &Arc<Shared>, session: &str, id: &str, app_card: bool) {
    let entry = json!({"vwToolAsk":app_card, "detail":{"kind":"approval",
        "effect":{"kind":"tool", "toolName":TOOL, "input":args()}, "requiredPermissions":[]}});
    let scope = super::super::grants::scope_of(&entry);
    assert!(scope.keeps());
    shared.ask_grants.note_callback(id, session, session, scope);
    let mut pending = shared.ask_grants.claim(id).unwrap();
    capture_claimed_rule(shared, &mut pending).await;
    shared
        .ask_grants
        .keep(pending, AnsweredBy::Person, 1)
        .unwrap();
}

async fn rule(shared: &Arc<Shared>, session: &str) -> Result<bool, String> {
    person_policy::permission(
        shared,
        session,
        session,
        "next-call",
        "process_start",
        &args(),
    )
    .await
}

fn config(f: &Fixture, text: &str) {
    std::fs::write(
        f.core.shared.instructions.own_home.join("config.toml"),
        text,
    )
    .unwrap();
}

#[tokio::test]
async fn rule_grant_ask_after_grants_opens_person_card() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    f.load("second", &f.root.join("project"), &[], true);
    config(&f, "");
    assert_eq!(rule(&f.core.shared, "first").await, Ok(false));
    keep(&f.core.shared, "first", "native", false).await;
    keep(&f.core.shared, "second", "app", true).await;
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    invalidate_person_rules(&f.core.shared);
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move { rule(&shared, "first").await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !f.core.asks().is_empty(),
        "the new Ask rule must open a card"
    );
    let calls = calls(&f.core.shared).unwrap();
    assert_eq!(
        lock(calls).back().unwrap().entry["detail"]["vwPersonToolRule"],
        true
    );
    let remaining = f.core.shared.ask_grants.list();
    assert_eq!(remaining, [] as [vw_ask::SessionGrant; 0]);
    task.abort();
    let _ = task.await;
    let shared = f.core.shared.clone();
    let second = tokio::spawn(async move { rule(&shared, "second").await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !second.is_finished()
            && lock(calls)
                .back()
                .is_none_or(|call| call.session != "second")
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    assert_eq!(
        lock(calls).back().unwrap().entry["detail"]["vwPersonToolRule"],
        true
    );
    assert_eq!(lock(calls).back().unwrap().session, "second");
    second.abort();
    let _ = second.await;
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_ask_after_native_grant_before_first_hook_opens_card() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "");
    keep(&f.core.shared, "first", "native", false).await;
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move { rule(&shared, "first").await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !f.core.asks().is_empty(),
        "the new Ask rule must open a card"
    );
    task.abort();
    let _ = task.await;
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_ask_before_native_grant_before_first_hook_still_covers() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    keep(&f.core.shared, "first", "native", false).await;
    assert_eq!(rule(&f.core.shared, "first").await, Ok(true));
    assert_eq!(f.core.shared.ask_grants.list().len(), 1);
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_ask_then_unset_does_not_restore() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "");
    keep(&f.core.shared, "first", "native", false).await;
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move { rule(&shared, "first").await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_ne!(f.core.asks(), [] as [vw_ask::Ask; 0]);
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    task.abort();
    let _ = task.await;
    config(&f, "");
    assert_eq!(rule(&f.core.shared, "first").await, Ok(false));
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_ask_before_app_grant_still_covers() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    keep(&f.core.shared, "first", "app", true).await;
    assert_eq!(rule(&f.core.shared, "first").await, Ok(true));
    assert_eq!(f.core.shared.ask_grants.list().len(), 1);
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_other_project_never_preserves_later_ask_choice() {
    let f = Fixture::new().await;
    let first = f.root.join("first-project");
    let second = f.root.join("second-project");
    f.load("first", &first, &[], true);
    f.load("second", &second, &[], true);
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    std::fs::create_dir_all(first.join(".vibe")).unwrap();
    std::fs::write(
        first.join(".vibe/config.toml"),
        "[tools.vw_process_start]\npermission='never'\n",
    )
    .unwrap();
    keep(&f.core.shared, "second", "native", false).await;
    assert!(rule(&f.core.shared, "first").await.is_err());
    assert_eq!(f.core.shared.ask_grants.list().len(), 1);
    assert_eq!(rule(&f.core.shared, "second").await, Ok(true));
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_never_after_grant_refuses_and_ends_it() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "");
    assert_eq!(rule(&f.core.shared, "first").await, Ok(false));
    keep(&f.core.shared, "first", "native", false).await;
    config(&f, "[tools.vw_process_start]\npermission='never'\n");
    assert_eq!(
        rule(&f.core.shared, "first").await,
        Err(format!(
            "Not run: your rule for \"{}\" says Never.",
            vw_vocabulary::own_tools::PROCESS_START
        ))
    );
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_ask_before_grant_still_covers() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    // Prime the rules as the first hook does before the later native approval.
    let payload =
        json!({"session_id":"first", "tool_call_id":"check", "tool_name":"file_system.read_file"});
    assert_eq!(
        person_policy::person_rule_in_hook(&f.core.shared, &payload).await,
        Ok(())
    );
    keep(&f.core.shared, "first", "native", false).await;
    assert_eq!(rule(&f.core.shared, "first").await, Ok(true));
    assert_eq!(f.core.shared.ask_grants.list().len(), 1);
    f.finish().await;
}

#[tokio::test]
async fn rule_grant_ask_unset_ask_between_reads_opens_new_card() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    let ask = "[tools.vw_process_start]\npermission='ask'\n";
    config(&f, ask);
    keep(&f.core.shared, "first", "native", false).await;
    assert_eq!(rule(&f.core.shared, "first").await, Ok(true));
    assert_eq!(f.core.shared.ask_grants.list().len(), 1);

    // Neither write is followed by a rule read until the final call.
    config(&f, "");
    config(&f, ask);
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move { rule(&shared, "first").await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_ne!(f.core.asks(), [] as [vw_ask::Ask; 0]);
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    task.abort();
    let _ = task.await;
    f.finish().await;
}

#[tokio::test]
async fn unreadable_rule_delivers_once_without_session_grant() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "[tools\n");
    let mut events = f.core.shared.events.subscribe();
    let detail = json!({"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":TOOL, "input":args()}});
    let shared = f.core.shared.clone();
    let task =
        tokio::spawn(async move { approve(&shared, "first", "first", "call", detail).await });
    let id = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(card) = open(&f.core.shared).first() {
                break card.callback_id.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    super::super::cards::answer_by(
        &f.core.shared,
        Origin::Ui,
        "first".into(),
        id.clone(),
        json!({"type":"approval", "decision":{"type":"approve_for_session"}}),
        AnsweredBy::Person,
    )
    .await
    .unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    assert_once_notice(
        &f.core.shared,
        &id,
        &mut events,
        "Allowed once: the permission for this chat could not be kept because the settings could not be read.",
    );
    f.finish().await;
}

#[tokio::test]
async fn changed_source_during_app_answer_reports_once() {
    let f = Fixture::new().await;
    f.load("receipt-race", &f.root.join("project"), &[], true);
    config(&f, "");
    let mut events = f.core.shared.events.subscribe();
    let detail = json!({"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":TOOL, "input":args()}});
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move {
        approve(&shared, "receipt-race", "receipt-race", "call", detail).await
    });
    let id = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(card) = open(&f.core.shared).first() {
                break card.callback_id.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let shared = f.core.shared.clone();
    let answer_id = id.clone();
    let answer = tokio::spawn(async move {
        super::super::cards::answer_by(
            &shared,
            Origin::Ui,
            "receipt-race".into(),
            answer_id,
            json!({"type":"approval", "decision":{"type":"approve_for_session"}}),
            AnsweredBy::Person,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), RECEIPT_READY.notified())
        .await
        .unwrap();
    config(&f, "[tools.vw_secret_run]\npermission='ask'\n");
    assert_eq!(rule(&f.core.shared, "receipt-race").await, Ok(false));
    RECEIPT_CONTINUE.notify_one();
    answer.await.unwrap().unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    assert_once_notice(
        &f.core.shared,
        &id,
        &mut events,
        "Allowed once: the permission for this chat could not be kept because the settings changed.",
    );
    f.finish().await;
}

#[cfg(unix)]
#[tokio::test]
async fn linked_rule_retarget_revokes_kept_and_claimed_grants() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    let home = &f.core.shared.instructions.own_home;
    let logical = home.join("config.toml");
    let first = home.join("rules-a.toml");
    let second = home.join("rules-b.toml");
    let content = "[tools.vw_process_start]\npermission='ask'\n";
    std::fs::write(&first, content).unwrap();
    std::fs::write(&second, content).unwrap();
    let _ = std::fs::remove_file(&logical);
    symlink(&first, &logical).unwrap();
    keep(&f.core.shared, "first", "kept", true).await;
    let entry = json!({"vwToolAsk":true,"detail":{"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":TOOL, "input":args()}}});
    f.core.shared.ask_grants.note_callback(
        "claimed",
        "first",
        "first",
        super::super::grants::scope_of(&entry),
    );
    let mut pending = f.core.shared.ask_grants.claim("claimed").unwrap();
    capture_claimed_rule(&f.core.shared, &mut pending).await;
    std::fs::remove_file(&logical).unwrap();
    symlink(&second, &logical).unwrap();
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move { rule(&shared, "first").await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        f.core.shared.ask_grants.list().is_empty(),
        "retarget must revoke the old grant"
    );
    assert!(
        f.core
            .shared
            .ask_grants
            .keep(pending, AnsweredBy::Person, 1)
            .is_none(),
        "retarget must reject a delayed claim"
    );
    assert!(!f.core.asks().is_empty(), "the new Ask needs a new card");
    task.abort();
    let _ = task.await;
    f.finish().await;
}

#[tokio::test]
async fn source_edit_between_capture_and_keep_cannot_publish_stale_grant() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "[tools.vw_process_start]\npermission='ask'\n");
    let entry = json!({"detail":{"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":TOOL, "input":args()}}});
    let scope = super::super::grants::scope_of(&entry);
    assert!(scope.keeps());
    f.core
        .shared
        .ask_grants
        .note_callback("pending", "first", "first", scope);
    let mut pending = f.core.shared.ask_grants.claim("pending").unwrap();
    capture_claimed_rule(&f.core.shared, &mut pending).await;
    config(&f, "");
    assert_eq!(rule(&f.core.shared, "first").await, Ok(false));
    assert!(
        f.core
            .shared
            .ask_grants
            .keep(pending, AnsweredBy::Person, 1)
            .is_none()
    );
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    f.finish().await;
}

#[tokio::test]
async fn external_other_tool_edit_ends_grant_and_unset_does_not_restore() {
    let f = Fixture::new().await;
    f.load("first", &f.root.join("project"), &[], true);
    config(&f, "");
    assert_eq!(rule(&f.core.shared, "first").await, Ok(false));
    keep(&f.core.shared, "first", "native", false).await;
    config(&f, "[tools.vw_secret_run]\npermission='ask'\n");
    assert_eq!(rule(&f.core.shared, "first").await, Ok(false));
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    config(&f, "[tools.vw_process_start]\npermission='never'\n");
    assert!(rule(&f.core.shared, "first").await.is_err());
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    config(&f, "");
    assert_eq!(rule(&f.core.shared, "first").await, Ok(false));
    assert_eq!(
        f.core.shared.ask_grants.list(),
        [] as [vw_ask::SessionGrant; 0]
    );
    f.finish().await;
}
