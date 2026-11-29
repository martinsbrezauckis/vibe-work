//! Connected-browser close behavior in Accept edits and Full access.
//! Uses the parent close fixtures and fake helper pipe; registered by the parent test module.
use super::*;

async fn deny_close_card(core: &crate::Core, args: Value) {
    let shared = core.shared.clone();
    let task = tokio::spawn(async move {
        let mut args = args;
        crate::agent_tools::prepare(
            &shared,
            "s",
            "s",
            "close-mode-test",
            "chrome_session",
            &mut args,
        )
        .await
    });
    let id = super::super::read_consent_tests::wait_for_card(&core.shared, &task).await;
    tool_calls::answer_by(
        &core.shared,
        Origin::Ui,
        "s",
        &id,
        &json!({"decision":{"type":"deny"}}),
        vw_ask::AnsweredBy::Person,
    )
    .unwrap_or_else(|error| panic!("close pre-hook: {error:?}"));
    assert_eq!(
        task.await
            .unwrap_or_else(|error| panic!("close-card task: {error:?}"))
            .err()
            .as_deref(),
        Some(vw_ask::DECLINED)
    );
}

async fn full_pre_hook_has_no_card(core: &crate::Core, profile: &str) {
    let mut args = json!({"action":"close_browser","profileId":profile});
    let prepared = crate::agent_tools::prepare(
        &core.shared,
        "s",
        "s",
        "full-close-pre-hook",
        "chrome_session",
        &mut args,
    )
    .await
    .unwrap_or_else(|error| panic!("close pre-hook: {error:?}"));
    assert!(
        prepared.is_none(),
        "Full access must not wait for a close card"
    );
    assert!(matches!(tool_calls::open(&core.shared).as_slice(), []));
}

#[tokio::test]
async fn accept_edits_needs_a_close_approval_while_full_access_runs() {
    for (mode, should_close) in [("accept-edits", false), ("auto-approve", true)] {
        let (core, calls) = fixture_with_tools(&format!("firefox-close-mode-{mode}")).await;
        core.shared.access.observe_request(
            "session/approvalPolicy/update",
            "s",
            &json!({"approvalPolicy":mode}),
        );
        assert_eq!(core.shared.access.remembered("s").as_deref(), Some(mode));
        if should_close {
            full_pre_hook_has_no_card(&core, "firefox:agent").await;
            gateway::call(&core.shared, "s", "chrome_session", request())
                .await
                .unwrap();
        } else {
            deny_close_card(&core, request()).await;
        }
        assert_eq!(
            calls
                .lock_or_recover()
                .iter()
                .filter(|(tool, args)| tool == "chrome_status" && args["_firefoxWindow"] == "close")
                .count(),
            usize::from(should_close)
        );
        core.shutdown().await;
    }
}

#[tokio::test]
async fn chrome_and_edge_close_need_cards_in_accept_edits_and_run_in_full_access() {
    for profile in ["chrome:work", "edge:work"] {
        for (mode, should_stop) in [("accept-edits", false), ("auto-approve", true)] {
            let (core, calls) =
                fixture_with_tools(&format!("close-mode-{}-{mode}", profile.replace(':', "-")))
                    .await;
            let chrome = &core.shared.chrome_control;
            profile_bindings::remember(chrome, "s", profile, Some("old")).unwrap();
            chrome
                .tasks
                .lock_or_recover()
                .insert("old".into(), "s".into());
            chrome
                .work
                .lock_or_recover()
                .open("old", "s", "active", profile, None);
            core.shared.access.observe_request(
                "session/approvalPolicy/update",
                "s",
                &json!({"approvalPolicy":mode}),
            );
            assert_eq!(core.shared.access.remembered("s").as_deref(), Some(mode));
            let args = json!({"action":"close_browser","profileId":profile});
            if should_stop {
                full_pre_hook_has_no_card(&core, profile).await;
                gateway::call(&core.shared, "s", "chrome_session", args)
                    .await
                    .unwrap();
            } else {
                deny_close_card(&core, args).await;
            }
            assert_eq!(
                calls
                    .lock_or_recover()
                    .iter()
                    .filter(|(tool, args)| tool == "chrome_session" && args["action"] == "stop")
                    .count(),
                usize::from(should_stop)
            );
            core.shutdown().await;
        }
    }
}
