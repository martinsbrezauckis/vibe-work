//! Fake-owner checks of a saved sign-in after the vault dialog.
use super::consent_tests::{
    executed, person_core, person_helper, profiles, request, select_profile,
};
use super::*;
use std::sync::Mutex;

async fn consume_declined_decisions(core: &crate::Core) {
    for _ in 0..4 {
        core.shared.access.observe_request(
            "session/agent/update",
            "s",
            &json!({"agentName":"accept-edits"}),
        );
        assert!(
            prepare(&core.shared, "s", request("auth.fill", true), None)
                .await
                .is_err()
        );
    }
}

/// The connected extension can change after the person answers the vault dialog.
#[tokio::test]
async fn late_capability_loss_refuses_accept_edits_and_keeps_full_access() {
    let (core, keys, _, root) = person_core("late-target-capability").await;
    let capabilities = Arc::new(Mutex::new(vec!["login.targets.v1"]));
    let seen = super::super::test_support::answering_with_extension(
        &core.shared,
        capabilities.clone(),
        |_, args| person_helper(args),
    );
    // The fixture's first four decisions are Declined, then four Approved.
    consume_declined_decisions(&core).await;
    for profile in profiles()
        .into_iter()
        .filter(|p| p.starts_with("chrome:") || p.starts_with("edge:"))
    {
        select_profile(&core.shared, profile);
        for mode in ["accept-edits", "auto-approve"] {
            core.shared.access.observe_request(
                "session/agent/update",
                "s",
                &json!({"agentName":mode}),
            );
            *capabilities.lock().unwrap() = vec!["login.targets.v1"];
            let execution = prepare(&core.shared, "s", request("auth.fill", true), None)
                .await
                .expect("consent prepared the fill");
            let before = keys.login_counts();
            let writes = executed(&seen).len();
            *capabilities.lock().unwrap() = vec!["fields.protected.v1"];
            let result = execution
                .await
                .expect("the prepared fill returns an answer");
            if mode == "accept-edits" {
                assert_eq!(
                    result["vwMcpResult"]["structuredContent"]["error"]["code"],
                    "EXTENSION_UPDATE_REQUIRED",
                    "{profile}: {result}"
                );
                assert_eq!(keys.login_counts(), before, "{profile}");
                assert_eq!(executed(&seen).len(), writes, "{profile}");
            } else {
                // Full access deliberately keeps its existing extension contract.
                assert_eq!(
                    result["vwMcpResult"]["structuredContent"]["untrustedPageContent"]["data"]["filled"],
                    true,
                    "{profile}: {result}"
                );
                assert_eq!(
                    keys.login_counts().password_reads,
                    before.password_reads + 1,
                    "{profile}"
                );
                assert_eq!(keys.login_counts().lookups, before.lookups, "{profile}");
                assert_eq!(executed(&seen).len(), writes + 1, "{profile}");
            }
        }
    }
    core.shutdown().await;
    keys.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

/// A mode change after consent uses the current mode when checking the extension.
#[tokio::test]
async fn full_access_changing_to_accept_edits_refuses_lost_capability() {
    let (core, keys, _, root) = person_core("late-target-mode").await;
    let capabilities = Arc::new(Mutex::new(vec!["login.targets.v1"]));
    let seen = super::super::test_support::answering_with_extension(
        &core.shared,
        capabilities.clone(),
        |_, args| person_helper(args),
    );
    consume_declined_decisions(&core).await;
    select_profile(&core.shared, "chrome:p");
    core.shared.access.observe_request(
        "session/agent/update",
        "s",
        &json!({"agentName":"auto-approve"}),
    );
    let execution = prepare(&core.shared, "s", request("auth.fill", true), None)
        .await
        .expect("the person approved the checked fill");
    let before = keys.login_counts();
    let writes = executed(&seen).len();
    core.shared.access.observe_request(
        "session/agent/update",
        "s",
        &json!({"agentName":"accept-edits"}),
    );
    *capabilities.lock().unwrap() = vec!["fields.protected.v1"];
    let result = execution.await.expect("the extension refusal is a result");
    assert_eq!(
        result["vwMcpResult"]["structuredContent"]["error"]["code"], "EXTENSION_UPDATE_REQUIRED",
        "{result}"
    );
    assert_eq!(keys.login_counts(), before);
    assert_eq!(executed(&seen).len(), writes);
    core.shutdown().await;
    keys.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

/// A second chat cannot borrow the first chat's pending sign-in target or consent.
#[tokio::test]
async fn second_chat_cannot_take_pending_sign_in_after_consent() {
    let (core, keys, _, root) = person_core("late-target-other-chat").await;
    let capabilities = Arc::new(Mutex::new(vec!["login.targets.v1"]));
    let seen = super::super::test_support::answering_with_extension(
        &core.shared,
        capabilities.clone(),
        |_, args| person_helper(args),
    );
    consume_declined_decisions(&core).await;
    select_profile(&core.shared, "chrome:p");
    core.shared.access.observe_request(
        "session/agent/update",
        "s",
        &json!({"agentName":"accept-edits"}),
    );
    let execution = prepare(&core.shared, "s", request("auth.fill", true), None)
        .await
        .expect("the first chat prepared the checked fill");
    let before = keys.login_counts();
    let writes = executed(&seen).len();
    super::super::test_support::chat(&core.shared, "other");
    core.shared.access.observe_request(
        "session/agent/update",
        "other",
        &json!({"agentName":"accept-edits"}),
    );
    let Err(error) = prepare(&core.shared, "other", request("auth.fill", true), None).await else {
        panic!("the second chat must not borrow this browser session")
    };
    assert!(error.contains("another chat"), "{error}");
    assert_eq!(keys.login_counts(), before);
    assert_eq!(executed(&seen).len(), writes);
    *capabilities.lock().unwrap() = vec!["fields.protected.v1"];
    let result = execution.await.expect("the first chat gets a refusal");
    assert_eq!(
        result["vwMcpResult"]["structuredContent"]["error"]["code"], "EXTENSION_UPDATE_REQUIRED",
        "{result}"
    );
    assert_eq!(keys.login_counts(), before);
    assert_eq!(executed(&seen).len(), writes);
    core.shutdown().await;
    keys.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}
