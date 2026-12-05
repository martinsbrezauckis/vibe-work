//! Reported receipt wait-budget behavior while approvals or questions in the chat tree stay open.
use super::receipts::NOT_STARTED_BY_VIBE;
use super::receipts_wait::{WAIT_EXPIRED, check};
use crate::feature_test_core::Fixture;
use std::time::{Duration, Instant};
use vw_ask::{AnsweredBy, Choice, Requester, Scope};

const LIMIT: Duration = Duration::from_secs(60);

fn ago(secs: u64) -> Instant {
    Instant::now()
        .checked_sub(Duration::from_secs(secs))
        .expect("monotonic clock past test offset")
}

#[tokio::test(start_paused = true)]
async fn open_approval_in_same_chat_pauses_reported_lifetime() {
    let f = Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    let mut ask = f.core.shared.asks.open_own(
        "approval",
        Some("chat".into()),
        Requester::Agent,
        vec![Choice::Once, Choice::No],
        None,
    );
    tokio::time::advance(Duration::from_secs(75)).await;
    // Also verify once settled right before take().
    f.core.shared.asks.settle(
        &ask.ask.id,
        crate::ask::allowed(AnsweredBy::Person, Scope::Once),
    );
    let _ = ask.closed().await;
    assert_eq!(
        check(
            &f.core.shared,
            "chat",
            "mcp_vw.process_list",
            Some(ago(75)),
            LIMIT
        ),
        Ok(())
    );
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn still_open_question_in_subagent_family_pauses_reported_lifetime() {
    let f = Fixture::new().await;
    f.load("owner", &f.root.join("project"), &[], true);
    let _ = f.core.shared.store.load(
        serde_json::json!({
            "session": { "id": "owner", "cwd": f.root.join("project"), "status": { "type": "idle" } },
            "turns": [], "childSessions": [{ "id": "child" }], "history": []
        }),
        vw_session::LoadKind::New,
    );
    let _ = f.core.shared.store.load(
        serde_json::json!({
            "session": { "id": "child", "cwd": f.root.join("project"), "status": { "type": "idle" } },
            "turns": [], "childSessions": [], "history": []
        }),
        vw_session::LoadKind::New,
    );
    let _ask = f.core.shared.asks.open(
        "user_input",
        Some("child".into()),
        AnsweredBy::Person,
        vec![Choice::Once],
        None,
    );
    tokio::time::advance(Duration::from_secs(70)).await;
    assert_eq!(
        check(
            &f.core.shared,
            "owner",
            "mcp_vw.process_list",
            Some(ago(70)),
            LIMIT
        ),
        Ok(())
    );
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn approval_in_another_chat_does_not_pause_reported_lifetime() {
    let f = Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    f.load("other", &f.root.join("project"), &[], true);
    let _ask = f.core.shared.asks.open_own(
        "approval",
        Some("other".into()),
        Requester::Agent,
        vec![Choice::Once, Choice::No],
        None,
    );
    tokio::time::advance(Duration::from_secs(70)).await;
    assert_eq!(
        check(
            &f.core.shared,
            "chat",
            "mcp_vw.process_list",
            Some(ago(70)),
            LIMIT
        )
        .err()
        .as_deref(),
        Some(NOT_STARTED_BY_VIBE)
    );
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn call_that_waited_behind_approval_and_still_expired_after_gets_wait_reply() {
    let f = Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    let mut ask = f.core.shared.asks.open_own(
        "approval",
        Some("chat".into()),
        Requester::Agent,
        vec![Choice::Once, Choice::No],
        None,
    );
    tokio::time::advance(Duration::from_secs(70)).await;
    f.core.shared.asks.settle(
        &ask.ask.id,
        crate::ask::allowed(AnsweredBy::Person, Scope::Once),
    );
    let _ = ask.closed().await;
    tokio::time::advance(Duration::from_secs(65)).await;
    assert_eq!(
        check(
            &f.core.shared,
            "chat",
            "mcp_vw.process_list",
            Some(ago(135)),
            LIMIT,
        )
        .err()
        .as_deref(),
        Some(WAIT_EXPIRED)
    );
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn overlapping_parent_and_child_asks_are_merged_without_double_counting() {
    let f = Fixture::new().await;
    f.load("owner", &f.root.join("project"), &[], true);
    let _ = f.core.shared.store.load(
        serde_json::json!({
            "session": { "id": "owner", "cwd": f.root.join("project"), "status": { "type": "idle" } },
            "turns": [], "childSessions": [{ "id": "child" }], "history": []
        }),
        vw_session::LoadKind::New,
    );
    let _ = f.core.shared.store.load(
        serde_json::json!({
            "session": { "id": "child", "cwd": f.root.join("project"), "status": { "type": "idle" } },
            "turns": [], "childSessions": [], "history": []
        }),
        vw_session::LoadKind::New,
    );
    let mut parent = f.core.shared.asks.open_own(
        "approval",
        Some("owner".into()),
        Requester::Agent,
        vec![Choice::Once, Choice::No],
        None,
    );
    tokio::time::advance(Duration::from_secs(30)).await;
    let mut child = f.core.shared.asks.open_own(
        "approval",
        Some("child".into()),
        Requester::Agent,
        vec![Choice::Once, Choice::No],
        None,
    );
    tokio::time::advance(Duration::from_secs(20)).await;
    f.core.shared.asks.settle(
        &parent.ask.id,
        crate::ask::allowed(AnsweredBy::Person, Scope::Once),
    );
    let _ = parent.closed().await;
    tokio::time::advance(Duration::from_secs(30)).await;
    f.core.shared.asks.settle(
        &child.ask.id,
        crate::ask::allowed(AnsweredBy::Person, Scope::Once),
    );
    let _ = child.closed().await;
    // Union of [0..50s] and [30..80s] is 80s paused; 55s unpaused stays within 60s, 65s unpaused expires.
    tokio::time::advance(Duration::from_secs(55)).await;
    assert_eq!(
        check(
            &f.core.shared,
            "owner",
            "mcp_vw.process_list",
            Some(ago(135)),
            LIMIT,
        ),
        Ok(())
    );
    tokio::time::advance(Duration::from_secs(10)).await;
    assert_eq!(
        check(
            &f.core.shared,
            "owner",
            "mcp_vw.process_list",
            Some(ago(145)),
            LIMIT,
        )
        .err()
        .as_deref(),
        Some(WAIT_EXPIRED)
    );
    f.finish().await;
}

#[tokio::test(start_paused = true)]
async fn branch_fork_ask_does_not_pause_parent_reported_lifetime() {
    let f = Fixture::new().await;
    f.load("owner", &f.root.join("project"), &[], true);
    let _ = f.core.shared.store.load(
        serde_json::json!({
            "session": { "id": "fork", "parentSessionId": "owner", "cwd": f.root.join("project"), "status": { "type": "idle" } },
            "turns": [], "childSessions": [], "history": []
        }),
        vw_session::LoadKind::New,
    );
    let _ask = f.core.shared.asks.open_own(
        "approval",
        Some("fork".into()),
        Requester::Agent,
        vec![Choice::Once, Choice::No],
        None,
    );
    tokio::time::advance(Duration::from_secs(70)).await;
    assert_eq!(
        check(
            &f.core.shared,
            "owner",
            "mcp_vw.process_list",
            Some(ago(70)),
            LIMIT
        )
        .err()
        .as_deref(),
        Some(NOT_STARTED_BY_VIBE)
    );
    f.finish().await;
}
