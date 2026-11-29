//! The v2 private owner RPC is the only path that may carry a protected page value to the vault core.
use serde_json::json;

use super::{Browser, private_capture, read_consent_tests, test_support};

// PREDICT: the pre-v2 app has only the fixed refusal and never calls owner.captureSecret.
#[tokio::test]
async fn v2_owner_capture_uses_private_pipe_and_returns_only_a_native_value() {
    let core = read_consent_tests::core("private-capture-owner-v2").await;
    let seen = test_support::answering(&core.shared, |method, args| match method {
        "chrome_status" => {
            json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:p","connected":true,"helperCapabilities":["vault.capture.v2"],"extensionCapabilities":["vault.capture.v2"]}]}})
        }
        "owner.captureSecret" => {
            assert_eq!(
                args,
                &json!({"sessionId":"t","action":"secret.capture","args":{"tabId":7,"ref":"e42"}})
            );
            json!({"status":"completed","data":{"privateValue":"synthetic-password-17","origin":"https://example.test","documentId":"d1"}})
        }
        _ => panic!("unexpected helper method"),
    });
    let capture = private_capture::capture(&core.shared, "s", "t", 7, "e42", Browser::Chrome)
        .await
        .expect("v2 private capture");
    assert_eq!(capture.value.as_str(), "synthetic-password-17");
    assert_eq!(capture.origin, "https://example.test");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "owner.captureSecret")
            .count(),
        1
    );
    core.shutdown().await;
}

#[cfg(feature = "your-edge")]
#[tokio::test]
async fn edge_full_access_uses_its_own_profile_and_private_reply() {
    let core = read_consent_tests::core("private-capture-edge-full").await;
    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"auto-approve"}),
    );
    core.shared
        .chrome_control
        .work
        .lock()
        .unwrap()
        .open("t", "s", "active", "edge:p", None);
    let seen = test_support::answering(&core.shared, |method, _| match method {
        "chrome_status" => json!({"structuredContent":{
            "sessions":[{"sessionId":"t","profileId":"edge:p"}],
            "profiles":[{"profileId":"edge:p","connected":true,"helperCapabilities":["vault.capture.v2"],"extensionCapabilities":["vault.capture.v2"]}]
        }}),
        "owner.captureSecret" => json!({"status":"completed","data":{
            "privateValue":"synthetic-edge-password-31",
            "origin":"https://edge.example.test",
            "documentId":"edge-document"
        }}),
        _ => panic!("unexpected helper method"),
    });
    let capture = private_capture::capture(&core.shared, "s", "t", 9, "e91", Browser::Edge)
        .await
        .expect("Edge v2 private capture");
    assert_eq!(capture.value.as_str(), "synthetic-edge-password-31");
    assert_eq!(capture.origin, "https://edge.example.test");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "owner.captureSecret")
            .count(),
        1
    );
    core.shutdown().await;
}

#[tokio::test]
async fn v1_helper_refuses_before_any_private_request() {
    let core = read_consent_tests::core("private-capture-owner-v1").await;
    let seen = test_support::answering(&core.shared, |method, _| match method {
        "chrome_status" => {
            json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:p","connected":true,"helperCapabilities":["vault.capture.v1"],"extensionCapabilities":["vault.capture.v1"]}]}})
        }
        _ => panic!("v1 helper must receive no capture method"),
    });
    let reason = private_capture::capture(&core.shared, "s", "t", 7, "e42", Browser::Chrome)
        .await
        .err()
        .expect("v1 helper refused");
    assert_eq!(
        reason,
        "The Chrome or Edge browser extension must be updated first to save this page's value to the vault."
    );
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "owner.captureSecret")
    );
    core.shutdown().await;
}

#[tokio::test]
async fn published_0115_extension_refuses_once_with_update_sentence() {
    for (target, browser, profile) in [
        ("chrome", Browser::Chrome, "chrome:p"),
        ("edge", Browser::Edge, "edge:p"),
    ] {
        if browser == Browser::Edge && !cfg!(feature = "your-edge") {
            continue;
        }
        let core = read_consent_tests::core(&format!("capture-0115-{target}")).await;
        if browser == Browser::Edge {
            core.shared
                .chrome_control
                .work
                .lock()
                .unwrap()
                .open("t", "s", "active", profile, None);
        }
        let seen = test_support::answering(&core.shared, move |method, _| match method {
            "chrome_status" => json!({"structuredContent":{
                "sessions":[{"sessionId":"t","profileId":profile}],
                "profiles":[{"profileId":profile,"connected":true,
                    "helperCapabilities":["vault.capture.v2"],
                    "extensionCapabilities":["vault.capture.v1","transport.contract.v1"]}]
            }}),
            _ => panic!("published 0.1.15 extension must receive no capture request"),
        });
        let reason = private_capture::capture(&core.shared, "s", "t", 7, "e42", browser)
            .await
            .err()
            .expect("published 0.1.15 extension refused");
        assert_eq!(
            reason,
            "The Chrome or Edge browser extension must be updated first to save this page's value to the vault."
        );
        assert_eq!(
            reason.matches('.').count(),
            1,
            "one plain sentence, no retry loop"
        );
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|(method, _)| method == "chrome_status")
                .count(),
            1
        );
        core.shutdown().await;
    }
}

// PREDICT: an extension-only v2 claim currently reaches owner.captureSecret because the app does not check the
// helper's own capability. The final helper contract requires both sides of the negotiated pair.
#[tokio::test]
async fn extension_v2_without_helper_v2_refuses_before_private_request() {
    let core = read_consent_tests::core("private-capture-helper-missing-v2").await;
    let seen = test_support::answering(&core.shared, |method, _| match method {
        "chrome_status" => json!({"structuredContent":{
            "sessions":[{"sessionId":"t","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:p","connected":true,
                "helperCapabilities":[],"extensionCapabilities":["vault.capture.v2"]}]
        }}),
        "owner.captureSecret" => json!({"status":"completed","data":{
            "privateValue":"synthetic-password-17", "origin":"https://example.test", "documentId":"d1"
        }}),
        _ => panic!("unexpected helper method"),
    });
    let reason = private_capture::capture(&core.shared, "s", "t", 7, "e42", Browser::Chrome)
        .await
        .err()
        .expect("helper missing v2 refused");
    assert!(reason.contains("does not support private vault capture"));
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|(method, _)| method != "owner.captureSecret")
    );
    core.shutdown().await;
}

#[tokio::test]
async fn helper_error_and_second_chat_never_expose_the_private_value() {
    let core = read_consent_tests::core("private-capture-owner-error").await;
    let seen = test_support::answering(&core.shared, |method, _| match method {
        "chrome_status" => {
            json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"chrome:p"}],
                "profiles":[{"profileId":"chrome:p","connected":true,"helperCapabilities":["vault.capture.v2"],"extensionCapabilities":["vault.capture.v2"]}]}})
        }
        "owner.captureSecret" => {
            json!({"rpcError":{"code":-32000,"message":"synthetic-password-17 leaked by page"}})
        }
        _ => json!({}),
    });
    let reason = private_capture::capture(&core.shared, "s", "t", 7, "e42", Browser::Chrome)
        .await
        .err()
        .expect("helper refused");
    assert!(!reason.contains("synthetic-password-17"));
    test_support::chat(&core.shared, "other");
    let reason = private_capture::capture(&core.shared, "other", "t", 7, "e42", Browser::Chrome)
        .await
        .err()
        .expect("other chat refused");
    assert!(!reason.contains("synthetic-password-17"));
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "owner.captureSecret")
            .count(),
        1
    );
    core.shutdown().await;
}

#[tokio::test]
async fn empty_ref_and_missing_tab_refuse_without_helper_contact() {
    let core = read_consent_tests::core("private-capture-invalid-input").await;
    let seen = test_support::answering(&core.shared, |_, _| json!({}));
    for (tab, reference) in [(0, "e42"), (7, "")] {
        assert!(
            private_capture::capture(&core.shared, "s", "t", tab, reference, Browser::Chrome)
                .await
                .is_err()
        );
    }
    assert!(seen.lock().unwrap().is_empty());
    core.shutdown().await;
}

#[tokio::test]
async fn stopped_session_during_private_reply_refuses_before_vault_save() {
    let core = read_consent_tests::core("private-capture-stopped-session").await;
    let weak = std::sync::Arc::downgrade(&core.shared);
    test_support::answering(&core.shared, move |method, _| match method {
        "chrome_status" => {
            json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"chrome:p"}],
                "profiles":[{"profileId":"chrome:p","connected":true,"helperCapabilities":["vault.capture.v2"],"extensionCapabilities":["vault.capture.v2"]}]}})
        }
        "owner.captureSecret" => {
            if let Some(shared) = weak.upgrade() {
                shared
                    .chrome_control
                    .work
                    .lock()
                    .unwrap()
                    .close_chat_profile("s", "chrome:p");
            }
            json!({"status":"completed","data":{"privateValue":"synthetic-password-17","origin":"https://example.test","documentId":"d1"}})
        }
        _ => json!({}),
    });
    let reason = private_capture::capture(&core.shared, "s", "t", 7, "e42", Browser::Chrome)
        .await
        .err()
        .expect("stopped session refused");
    assert!(!reason.contains("synthetic-password-17"));
    core.shutdown().await;
}

#[tokio::test]
async fn full_and_accept_edits_save_private_value_without_agent_or_card_leak() {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(
            || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"),
            std::path::PathBuf::from,
        )
        .join(format!("chrome-private-vault-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let keys = crate::refresh_notice_tests::memory_keys(&root).await;
    let fixture_keys = keys.clone();
    let core = crate::offline_core::start_with("chrome-private-vault-save", move |config, dir| {
        config.keys = Some(fixture_keys);
        config.chrome_control.package = Some(dir.join("chrome-package"));
        config.agent_tools = Some(crate::AgentToolsConfig::new(
            dir.join("tools"),
            dir.join("data"),
            None,
        ));
    })
    .await;
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"s"},"history":[],"turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"auto-approve"}),
    );
    core.shared
        .chrome_control
        .tasks
        .lock()
        .unwrap()
        .insert("t".into(), "s".into());
    core.shared
        .chrome_control
        .work
        .lock()
        .unwrap()
        .open("t", "s", "active", "chrome:p", None);
    test_support::answering(&core.shared, |method, _| match method {
        "chrome_status" => json!({"structuredContent":{
            "sessions":[{"sessionId":"t","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:p","connected":true,
                "helperCapabilities":["vault.capture.v2"],"extensionCapabilities":["vault.capture.v2"]}]
        }}),
        "owner.captureSecret" => json!({"status":"completed","data":{
            "privateValue":"synthetic-password-17", "origin":"https://example.test", "documentId":"d1"
        }}),
        _ => panic!("unexpected helper method"),
    });
    let mut args =
        json!({"target":"chrome","sessionId":"t","tabId":7,"ref":"e42","name":"test_login"});
    let execute = crate::agent_tools::prepare(
        &core.shared,
        "s",
        "s",
        "call",
        vw_agent_tools::wire::tools::BROWSER_CAPTURE_SECRET,
        &mut args,
    )
    .await
    .expect("private capture prepared")
    .expect("private capture deferred");
    let receipt = execute.await.expect("private value stored");
    assert_eq!(receipt["name"], "test_login");
    assert_eq!(receipt["source"], "browser");
    assert!(!receipt.to_string().contains("synthetic-password-17"));
    let entries = keys.project_secrets().await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        keys.secret_value(entries[0].id.clone(), None)
            .await
            .unwrap()
            .expose(),
        "synthetic-password-17"
    );
    assert_eq!(core.shared.asks.list(), Vec::<vw_ask::Ask>::new());
    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"accept-edits"}),
    );
    assert_accept_edits_capture(&core).await;
    let entries = keys.project_secrets().await.unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().any(|entry| entry.name == "accepted_login"));
    assert!(!entries.iter().any(|entry| entry.name == "denied_login"));
    core.shutdown().await;
    keys.shutdown().await;
}

async fn assert_accept_edits_capture(core: &crate::Core) {
    for (name, decision, stored) in [
        ("accepted_login", "approve", true),
        ("denied_login", "deny", false),
    ] {
        let shared = core.shared.clone();
        let name = name.to_owned();
        let pending_name = name.clone();
        let pending = tokio::spawn(async move {
            let mut args = json!({"target":"chrome","sessionId":"t","tabId":7,"ref":"e42","name":pending_name});
            let action = crate::agent_tools::prepare(
                &shared,
                "s",
                "s",
                "call",
                vw_agent_tools::wire::tools::BROWSER_CAPTURE_SECRET,
                &mut args,
            )
            .await?
            .ok_or("private capture was not deferred")?;
            action.await
        });
        let card = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(card) = core
                    .shared
                    .asks
                    .list()
                    .into_iter()
                    .find(|a| a.kind == "vault_save")
                {
                    break card;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("edits-mode save card");
        assert!(
            !serde_json::to_string(&card)
                .unwrap()
                .contains("synthetic-password-17")
        );
        crate::ask::cards::answer(
            &core.shared,
            crate::Origin::Ui,
            "s".into(),
            card.id.strip_prefix("callback:").unwrap().into(),
            json!({"type":"approval","decision":{"type":decision}}),
        )
        .await
        .expect("person answered save card");
        let result = pending.await.unwrap();
        if stored {
            let receipt = result.expect("approved capture saved");
            assert_eq!(receipt["name"], name);
            assert!(!receipt.to_string().contains("synthetic-password-17"));
        } else {
            assert!(result.unwrap_err().contains("declined"));
        }
    }
}
