//! Browser-incarnation marks across current connected-browser access modes.
//! Uses the parent close fixtures and fake helper pipe; registered by the parent test module.
use super::*;

/// Edge, mixed-case Chrome UUIDs, and Accept edits / Full access preserve the mark until an
/// approved `close_browser` answer runs.
#[tokio::test]
async fn edge_uuid_and_access_modes_preserve_and_clear_observer_mark() {
    let (core, calls) = super::super::agent_firefox_close_tests::fixture_with_tools(
        "close-incarnation-observer-variants",
    )
    .await;
    let upper_uuid = "chrome:AAAAAAAA-AAAA-4AAA-8AAA-AAAAAAAAAAAA";
    let lower_uuid = "chrome:aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    super::super::profiles::paired(&core.shared.chrome_control, lower_uuid, None);
    observed_by_owner(&core, &profile_row(lower_uuid, "u-a"));
    bind_session(&core, "s", "uuid-s1", lower_uuid);
    created_by(&core, "s", "uuid-s1", 7);
    observed_by_owner(&core, &profile_row(lower_uuid, "u-b"));

    open_session(&core, "s", "uuid-s2", lower_uuid, "active");
    let (uuid_answer, _) = close_chat_with(
        &core,
        "s",
        upper_uuid,
        live_status("uuid-s2", "s", lower_uuid, Some(9), "u-b"),
        &[],
    )
    .await;
    assert!(
        uuid_answer.to_string().contains(MIXED_FAILURE),
        "mixed browser-close failure must be reported"
    );

    // Edge across an unapproved Accept edits close, then Full access follow-up.
    observed_by_owner(&core, &profile_row("edge:work", "edge-a"));
    bind_session(&core, "s", "edge-s1", "edge:work");
    created_by(&core, "s", "edge-s1", 7);
    observed_by_owner(&core, &profile_row("edge:work", "edge-b"));

    deny_close_and_preserve_edge_mark(&core, &calls).await;

    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"auto-approve"}),
    );
    let mut args = json!({"action":"close_browser","profileId":"edge:work"});
    let prepared = crate::agent_tools::prepare(
        &core.shared,
        "s",
        "s",
        "edge-mark-full-close-pre-hook",
        "chrome_session",
        &mut args,
    )
    .await
    .unwrap();
    assert!(
        prepared.is_none(),
        "Full access must not wait for a close card"
    );
    assert!(matches!(tool_calls::open(&core.shared).as_slice(), []));
    let (edge_answer, _) = close_chat_with(
        &core,
        "s",
        "edge:work",
        live_status("edge-s2", "s", "edge:work", Some(9), "edge-b"),
        &[],
    )
    .await;
    let edge_text = edge_answer.to_string();
    assert!(
        edge_text.contains(vw_vocabulary::texts::EDGE_NAME),
        "{edge_answer}"
    );
    assert!(edge_text.contains(MIXED_FAILURE), "{edge_answer}");

    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"auto-approve"}),
    );
    open_session(&core, "s", "edge-s3", "edge:work", "active");
    let (edge_second, _) = close_chat_with(
        &core,
        "s",
        "edge:work",
        live_status("edge-s3", "s", "edge:work", Some(10), "edge-b"),
        &[],
    )
    .await;
    let text = edge_second.to_string();
    assert!(
        text.contains(ALL_CLOSED) && text.contains(REPORTED_EARLIER),
        "{edge_second}"
    );
    core.shutdown().await;
}

async fn deny_close_and_preserve_edge_mark(
    core: &crate::Core,
    calls: &std::sync::Mutex<Vec<(String, Value)>>,
) {
    let chrome = &core.shared.chrome_control;
    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"accept-edits"}),
    );
    assert_eq!(
        core.shared.access.remembered("s").as_deref(),
        Some("accept-edits")
    );
    open_session(core, "s", "edge-s2", "edge:work", "active");
    let calls_before_card = calls.lock_or_recover().len();
    let shared = core.shared.clone();
    let task = tokio::spawn(async move {
        let mut args = json!({"action":"close_browser","profileId":"edge:work"});
        crate::agent_tools::prepare(
            &shared,
            "s",
            "s",
            "edge-close-mode-test",
            "chrome_session",
            &mut args,
        )
        .await
    });
    let id = super::super::read_consent_tests::wait_for_card(&core.shared, &task).await;
    assert_eq!(calls.lock_or_recover().len(), calls_before_card);
    assert!(
        chrome
            .agent_windows
            .lock_or_recover()
            .has_dropped("s", "edge:work")
    );
    tool_calls::answer_by(
        &core.shared,
        crate::Origin::Ui,
        "s",
        &id,
        &json!({"decision":{"type":"deny"}}),
        vw_ask::AnsweredBy::Person,
    )
    .unwrap_or_else(|error| panic!("answer the close card: {error:?}"));
    assert_eq!(
        task.await
            .unwrap_or_else(|error| panic!("close-card task: {error:?}"))
            .err()
            .as_deref(),
        Some(vw_ask::DECLINED)
    );
    assert_eq!(calls.lock_or_recover().len(), calls_before_card);
    assert!(
        chrome
            .agent_windows
            .lock_or_recover()
            .has_dropped("s", "edge:work")
    );
}
