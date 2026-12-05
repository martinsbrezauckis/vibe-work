//! Core-side vault preflight contract: the helper requires secret authority before returning `VAULT_REQUIRED`.
//! The preflight contains a public login name, never a vault value; the later writer owns that value.
use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer};
use vw_vault::SecretString;

pub(super) fn request(action: &str, named: bool) -> Value {
    let mut args = if action == "auth.basic" {
        json!({"url":"https://shop.example.test/login"})
    } else {
        json!({"ref":"field","tabId":7})
    };
    if named {
        args["login"] = json!("Demo");
    }
    json!({"sessionId":"t","action":action,"args":args})
}

pub(super) fn profiles() -> Vec<&'static str> {
    let mut profiles = vec!["chrome:p"];
    if cfg!(feature = "your-edge") {
        profiles.push("edge:p");
    }
    if cfg!(feature = "your-firefox") {
        profiles.push("firefox:p");
    }
    if cfg!(feature = "your-safari") {
        profiles.push("safari:p");
    }
    profiles
}

pub(super) fn select_profile(shared: &Shared, profile: &str) {
    shared
        .chrome_control
        .work
        .lock()
        .unwrap()
        .open("t", "s", "active", profile, None);
    if profile.starts_with("edge:") {
        shared
            .chrome_control
            .set_browser_enabled(super::super::agent_browser::Browser::Edge, true)
            .unwrap();
    }
    if profile.starts_with("firefox:") {
        shared
            .chrome_control
            .set_browser_enabled(super::super::agent_browser::Browser::Firefox, true)
            .unwrap();
    }
    if profile.starts_with("safari:") {
        let dir = shared.chrome_control.dir().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("safari-enabled.json"), "true").unwrap();
    }
    shared.chrome_control.owner.connected_profiles.observe(&json!({"profiles":[{
        "profileId":profile,"connected":true,
        "extensionVersion":if profile.starts_with("safari:") { crate::version() } else { "0.1.8" }
    }]}));
}

/// The calls that reached the helper as actions. The live status read made before a Chrome or Edge sign-in below
/// Full access (`login_targets`) is not one.
pub(super) fn executed(seen: &Mutex<Vec<(String, Value)>>) -> Vec<(String, Value)> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(tool, _)| tool == "chrome_execute")
        .cloned()
        .collect()
}

/// Models the pinned helper's ordering: auth.secrets is required before its checked vault target is returned.
#[tokio::test]
async fn named_vault_preflight_has_helper_authority_in_both_modes() {
    let core = super::super::read_consent_tests::core("vault-preflight-authority").await;
    let seen = super::super::test_support::answering_checked(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            return json!({"structuredContent":{"revision":1,"pendingProfiles":[]}});
        }
        assert_eq!(tool, "chrome_execute");
        assert!(
            args.get("_loginValue").is_none(),
            "preflight disclosed a vault value"
        );
        if !args["_approvedCapabilities"]
            .as_array()
            .is_some_and(|caps| caps.contains(&json!("auth.secrets")))
        {
            return json!({"structuredContent":{"status":"failed","error":{
                "code":"CAPABILITY_REQUIRED","details":{"capability":"auth.secrets","noEffect":true}}}});
        }
        json!({"structuredContent":{"status":"failed","operationId":"preflight-1","error":{
            "code":"VAULT_REQUIRED","details":{"noEffect":true,"target":{
                "origin":"https://shop.example.test","role":"password"}}}}})
    });
    let mut failures = Vec::new();
    for profile in profiles() {
        select_profile(&core.shared, profile);
        let selected = super::super::agent_browser::selected(
            &core.shared,
            "s",
            "chrome_execute",
            &request("auth.fill", true),
        );
        assert_eq!(
            selected,
            super::super::agent_browser::Browser::from_profile(profile)
        );
        for mode in ["accept-edits", "auto-approve"] {
            core.shared.access.observe_request(
                "session/agent/update",
                "s",
                &json!({"agentName":mode}),
            );
            for action in ["auth.fill", "auth.basic"] {
                if profile.starts_with("safari:") && action == "auth.basic" {
                    continue;
                }
                let before = seen.lock().unwrap().len();
                let Err(error) = prepare(&core.shared, "s", request(action, true), None).await
                else {
                    panic!("a fixture without a vault should stop after checked preflight")
                };
                let calls = seen.lock().unwrap();
                let sent = calls
                    .get(before..)
                    .and_then(|new| new.iter().find(|(tool, _)| tool == "chrome_execute"))
                    .map(|(_, args)| args);
                let valid_wire = sent.is_some_and(|sent| {
                    sent["action"] == action
                        && sent["_approvedCapabilities"]
                            .as_array()
                            .is_some_and(|caps| caps.contains(&json!("auth.secrets")))
                });
                let valid = valid_wire && error.contains("No vault is connected");
                eprintln!(
                    "vault preflight {profile} {mode} {action}: {} {error}",
                    if valid { "PASS" } else { "FAIL" }
                );
                if !valid {
                    failures.push(format!(
                        "{profile} {mode} {action}: wire={sent:?} error={error}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    core.shutdown().await;
}

#[tokio::test]
async fn unnamed_vault_and_raw_typing_do_not_gain_secret_authority() {
    let core = super::super::read_consent_tests::core("vault-preflight-boundary").await;
    let seen = super::super::test_support::answering(&core.shared, |_, _| {
        json!({"structuredContent":{"status":"failed","error":{
            "code":"CAPABILITY_REQUIRED","details":{"capability":"auth.secrets","noEffect":true}}}})
    });
    for action in ["auth.fill", "auth.basic"] {
        for login in [
            None,
            Some(Value::Null),
            Some(json!("")),
            Some(json!("   ")),
            Some(json!(7)),
        ] {
            let mut args = request(action, false);
            if let Some(login) = login {
                args["args"]["login"] = login;
            }
            let _ = escalation::send(&core.shared, "s", "chrome_execute", args, None).await;
            let calls = seen.lock().unwrap();
            let (_, sent) = calls.last().expect("helper preflight");
            assert!(
                !sent["_approvedCapabilities"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("auth.secrets")),
                "{action}: {sent}"
            );
        }
        let mut supplied = request(action, true);
        supplied["_loginValue"] = json!("caller-supplied-value");
        let _ = escalation::send(&core.shared, "s", "chrome_execute", supplied.clone(), None).await;
        {
            let calls = seen.lock().unwrap();
            let (_, sent) = calls
                .last()
                .expect("helper received direct private-value probe");
            assert!(
                !sent["_approvedCapabilities"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("auth.secrets")),
                "{action}: {sent}"
            );
        }
        let before = seen.lock().unwrap().len();
        let Err(error) = prepare(&core.shared, "s", supplied, None).await else {
            panic!("public {action} must reject caller-supplied vault values")
        };
        assert!(error.contains("invalid"), "{action}: {error}");
        assert_eq!(seen.lock().unwrap().len(), before);
    }
    let raw =
        json!({"sessionId":"t","action":"page.type","args":{"ref":"field","text":"raw secret"}});
    let error = escalation::send(&core.shared, "s", "chrome_execute", raw, None)
        .await
        .err()
        .expect("protected raw typing must be refused");
    assert!(error.contains("typing sensitive data"), "{error}");
    {
        let calls = seen.lock().unwrap();
        let (_, sent) = calls.last().expect("raw typing preflight");
        assert!(
            !sent["_approvedCapabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("auth.secrets"))
        );
    }
    super::super::test_support::chat(&core.shared, "other");
    let before = seen.lock().unwrap().len();
    let Err(error) = prepare(&core.shared, "other", request("auth.fill", true), None).await else {
        panic!("another chat's browser session cannot prepare a vault fill")
    };
    assert!(error.contains("another chat"), "{error}");
    assert_eq!(seen.lock().unwrap().len(), before);
    core.shutdown().await;
}

#[tokio::test]
async fn another_chat_cannot_borrow_a_concurrent_vault_preflight() {
    let core = super::super::read_consent_tests::core("vault-preflight-concurrent").await;
    super::super::test_support::chat(&core.shared, "other");
    core.shared.access.observe_request(
        "session/agent/update",
        "s",
        &json!({"agentName":"accept-edits"}),
    );
    let seen = super::super::test_support::answering_checked(&core.shared, |_, args| {
        assert!(args.get("_loginValue").is_none());
        json!({"structuredContent":{"status":"failed","operationId":"preflight-1","error":{
            "code":"VAULT_REQUIRED","details":{"noEffect":true,"target":{
                "origin":"https://shop.example.test","role":"password"}}}}})
    });
    let (owner, other) = tokio::join!(
        prepare(&core.shared, "s", request("auth.fill", true), None),
        prepare(&core.shared, "other", request("auth.fill", true), None),
    );
    let Err(owner_error) = owner else {
        panic!("owner's checked preflight must reach the missing-vault boundary")
    };
    let Err(other_error) = other else {
        panic!("other chat cannot borrow the owner's browser session")
    };
    assert!(
        owner_error.contains("No vault is connected"),
        "{owner_error}"
    );
    assert!(other_error.contains("another chat"), "{other_error}");
    {
        let calls = executed(&seen);
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0].1["_approvedCapabilities"]
                .as_array()
                .is_some_and(|caps| caps.contains(&json!("auth.secrets")))
        );
    }
    core.shutdown().await;
}

#[tokio::test]
async fn a_card_or_pin_role_never_reaches_the_vault() {
    let core = super::super::read_consent_tests::core("vault-preflight-protected-role").await;
    let seen = super::super::test_support::answering_checked(&core.shared, |_, args| {
        assert!(args.get("_loginValue").is_none());
        json!({"structuredContent":{"status":"failed","operationId":"preflight-1","error":{
            "code":"VAULT_REQUIRED","details":{"noEffect":true,"target":{
                "origin":"https://shop.example.test","role":args["args"]["ref"]}}}}})
    });
    for mode in ["accept-edits", "auto-approve"] {
        core.shared
            .access
            .observe_request("session/agent/update", "s", &json!({"agentName":mode}));
        for role in ["card", "pin"] {
            let mut args = request("auth.fill", true);
            args["args"]["ref"] = json!(role);
            let Err(error) = prepare(&core.shared, "s", args, None).await else {
                panic!("protected {role} target was not rejected")
            };
            assert!(
                error.contains("no checked login role"),
                "{mode} {role}: {error}"
            );
        }
    }
    assert_eq!(executed(&seen).len(), 4);
    core.shutdown().await;
}

/// The shipped helper rejects protected payment/PIN fields without a vault target, before any person prompt.
/// This is the core's response to that typed helper contract, with an unlocked synthetic vault present.
#[tokio::test]
async fn protected_card_pin_and_security_code_helper_refusals_never_ask_or_read_vault() {
    let (core, keys, prompts, root) = person_core("protected").await;
    let vault_reads_before = keys.login_counts();
    let seen = super::super::test_support::answering_checked(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            return json!({"structuredContent":{"revision":1,"pendingProfiles":[]}});
        }
        assert_eq!(tool, "chrome_execute");
        assert!(
            args.get("_loginValue").is_none(),
            "protected field received a secret"
        );
        let refusal_code = if args["args"]["ref"]
            .as_str()
            .is_some_and(|reference| reference.starts_with("safari:"))
        {
            "LOGIN_REFUSED"
        } else {
            "login_refused"
        };
        json!({"structuredContent":{"status":"failed","operationId":"protected-preflight","error":{
            "code":refusal_code,"details":{"noEffect":true}}}})
    });
    for profile in profiles() {
        select_profile(&core.shared, profile);
        for mode in ["accept-edits", "auto-approve"] {
            core.shared.access.observe_request(
                "session/agent/update",
                "s",
                &json!({"agentName":mode}),
            );
            for field in ["card", "pin", "security-code"] {
                let mut args = request("auth.fill", true);
                args["args"]["ref"] = json!(format!("{profile}:{field}"));
                let execution = prepare(&core.shared, "s", args, None)
                    .await
                    .expect("protected helper refusal returns without vault preparation");
                let result = execution.await.expect("protected helper refusal is final");
                let refusal_code = if profile.starts_with("safari:") {
                    "LOGIN_REFUSED"
                } else {
                    "login_refused"
                };
                assert_eq!(
                    result["vwMcpResult"]["structuredContent"]["untrustedPageContent"]["error"]["code"],
                    refusal_code,
                    "{profile} {mode} {field}: {result}"
                );
                assert_eq!(prompts.load(Ordering::SeqCst), 0);
                assert_eq!(keys.login_counts(), vault_reads_before);
            }
        }
    }
    let expected = profiles().len() * 2 * 3;
    assert_eq!(executed(&seen).len(), expected);
    core.shutdown().await;
    keys.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

struct PersonAnswers {
    prompts: Arc<AtomicUsize>,
    decisions: Mutex<Vec<Confirmation>>,
}
impl Confirmer for PersonAnswers {
    fn confirm(
        &self,
        request: &ConfirmationRequest,
    ) -> impl std::future::Future<Output = Confirmation> + Send {
        assert_eq!(request.method, browser_fill::METHOD);
        assert_eq!(request.params["login"], "Demo");
        assert_eq!(request.params["site"], "https://shop.example.test");
        self.prompts.fetch_add(1, Ordering::SeqCst);
        std::future::ready(self.decisions.lock().unwrap().remove(0))
    }
}

pub(super) async fn person_core(
    name: &str,
) -> (
    crate::Core,
    Arc<vw_keys::KeyService>,
    Arc<AtomicUsize>,
    std::path::PathBuf,
) {
    let parent = std::env::var_os("VW_TEST_ROOT").map_or_else(
        || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"),
        std::path::PathBuf::from,
    );
    let root = parent.join(format!("vault-preflight-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let keys = browser_fill::tests::memory_keys(&root).await;
    keys.create_vault(SecretString::new("fixture passphrase"))
        .await
        .unwrap();
    keys.store_login(
        "Demo".into(),
        "https://shop.example.test".into(),
        "fixture-user".into(),
        SecretString::new("fixture-password-0123"),
    )
    .await
    .unwrap();
    let prompts = Arc::new(AtomicUsize::new(0));
    let configured_keys = keys.clone();
    let core = crate::offline_core::start_with_confirmer(
        &format!("vault-preflight-{name}"),
        move |config, dir| {
            config.keys = Some(configured_keys);
            config.chrome_control.package = Some(dir.join("chrome-package"));
            config.agent_tools = Some(crate::AgentToolsConfig::new(
                dir.join("tools"),
                dir.join("data"),
                None,
            ));
        },
        PersonAnswers {
            prompts: prompts.clone(),
            decisions: Mutex::new(vec![
                Confirmation::Declined,
                Confirmation::Declined,
                Confirmation::Declined,
                Confirmation::Declined,
                Confirmation::Approved,
                Confirmation::Approved,
                Confirmation::Approved,
                Confirmation::Approved,
            ]),
        },
    )
    .await;
    vw_changes::prepare_root(&root.join("changes")).unwrap();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    crate::entry_projects::before_open(
        &core.shared,
        "session/start",
        &json!({"agentConfig":{"cwd":project}}),
    )
    .await
    .unwrap()
    .finish(&core.shared, &json!({"state":{"session":{"id":"s"}}}));
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"s","cwd":project,"workspaceRoots":[],
                "status":{"type":"running"}},"entries":[],"turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    core.shared
        .chrome_control
        .tasks
        .lock()
        .unwrap()
        .insert("t".into(), "s".into());
    (core, keys, prompts, root)
}

pub(super) fn person_helper(args: &Value) -> Value {
    if args.get("_loginValue").is_some() {
        assert_eq!(args["_approvedCapabilities"], json!(["auth.secrets"]));
        assert_eq!(args["_preflightOperationId"], "preflight-1");
        let value = args["_loginValue"].as_str().unwrap();
        if args["action"] == "auth.basic" {
            let parsed: Value = serde_json::from_str(value).unwrap();
            assert_eq!(parsed["username"], "fixture-user");
            assert_eq!(parsed["password"], "fixture-password-0123");
        } else {
            assert_eq!(value, "fixture-password-0123");
        }
        return json!({"structuredContent":{"status":"completed","data":{"filled":true}}});
    }
    if !args["_approvedCapabilities"]
        .as_array()
        .is_some_and(|caps| caps.contains(&json!("auth.secrets")))
    {
        return json!({"structuredContent":{"status":"failed","error":{
            "code":"CAPABILITY_REQUIRED","details":{"capability":"auth.secrets","noEffect":true}}}});
    }
    json!({"structuredContent":{"status":"failed","operationId":"preflight-1","error":{
        "code":"VAULT_REQUIRED","details":{"noEffect":true,"target":{
            "origin":"https://shop.example.test","role":"password"}}}}})
}

#[tokio::test]
async fn a_person_controls_named_fill_and_only_the_deferred_write_reads_a_password() {
    let (core, keys, prompts, root) = person_core("person").await;
    let seen =
        super::super::test_support::answering_checked(&core.shared, |_, args| person_helper(args));
    for mode in ["accept-edits", "auto-approve"] {
        core.shared
            .access
            .observe_request("session/agent/update", "s", &json!({"agentName":mode}));
        for action in ["auth.fill", "auth.basic"] {
            let Err(error) = prepare(&core.shared, "s", request(action, true), None).await else {
                panic!("person declined; no prepared write is valid")
            };
            assert!(
                error.to_lowercase().contains("declin"),
                "{mode} {action}: {error}"
            );
        }
    }
    assert_eq!(prompts.load(Ordering::SeqCst), 4);
    assert_eq!(keys.login_counts().password_reads, 0);
    assert_eq!(executed(&seen).len(), 4);
    for mode in ["accept-edits", "auto-approve"] {
        core.shared
            .access
            .observe_request("session/agent/update", "s", &json!({"agentName":mode}));
        for action in ["auth.fill", "auth.basic"] {
            let before = keys.login_counts().password_reads;
            let execution = prepare(&core.shared, "s", request(action, true), None)
                .await
                .expect("person's Allow once prepares a checked vault write");
            assert_eq!(
                keys.login_counts().password_reads,
                before,
                "{mode} {action}"
            );
            let result = execution.await.expect("person-approved write completes");
            assert_eq!(
                keys.login_counts().password_reads,
                before + 1,
                "{mode} {action}"
            );
            assert!(!result.to_string().contains("fixture-password-0123"));
        }
    }
    assert_eq!(prompts.load(Ordering::SeqCst), 8);
    assert_eq!(executed(&seen).len(), 12);
    core.shutdown().await;
    keys.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

/// The helper's answer to a value-free sign-in preflight on a fixture without a vault.
fn vault_required(tool: &str, args: &Value) -> Value {
    assert_eq!(tool, "chrome_execute");
    assert!(args.get("_loginValue").is_none());
    json!({"structuredContent":{"status":"failed","operationId":"preflight-1","error":{
        "code":"VAULT_REQUIRED","details":{"noEffect":true,"target":{
            "origin":"https://shop.example.test","role":"password"}}}}})
}

fn set_mode(shared: &Shared, mode: &str) {
    shared
        .access
        .observe_request("session/agent/update", "s", &json!({"agentName":mode}));
}

/// The extension's own check of the target field keeps a saved login out of card, PIN and security-code fields, and
/// the store extension may be older than the app. Below Full access a Chrome or Edge page-field sign-in is sent only
/// to an extension that reports the check; otherwise nothing is sent and the answer is the update-required outcome.
#[tokio::test]
async fn an_extension_without_the_target_check_gets_no_page_sign_in_below_full_access() {
    let core = super::super::read_consent_tests::core("login-targets-old").await;
    let capabilities: super::super::test_support::Capabilities =
        Arc::new(Mutex::new(vec!["fields.protected.v1", "vault.capture.v2"]));
    let seen = super::super::test_support::answering_with_extension(
        &core.shared,
        capabilities.clone(),
        vault_required,
    );
    let mut failures = Vec::new();
    for profile in profiles()
        .into_iter()
        .filter(|profile| profile.starts_with("chrome:") || profile.starts_with("edge:"))
    {
        select_profile(&core.shared, profile);
        let browser = super::super::agent_browser::Browser::from_profile(profile);
        let sentence = super::super::content::extension_update(browser.short_name());
        // Without Full access: refused, nothing sent, the existing outcome and sentence.
        set_mode(&core.shared, "accept-edits");
        *capabilities.lock().unwrap() = vec!["fields.protected.v1", "vault.capture.v2"];
        let before = executed(&seen).len();
        let answer = prepare(&core.shared, "s", request("auth.fill", true), None)
            .await
            .expect("an old extension is answered, not failed")
            .await
            .expect("the refusal is a result");
        let body = &answer["vwMcpResult"]["structuredContent"]["error"];
        if body["code"] != "EXTENSION_UPDATE_REQUIRED" || body["message"] != sentence.as_str() {
            failures.push(format!("{profile}: wrong refusal {answer}"));
        }
        if executed(&seen).len() != before {
            failures.push(format!("{profile}: the helper was sent a call"));
        }
        // The same extension in Full access, and an HTTP sign-in (no page field): unchanged.
        for (mode, action) in [
            ("auto-approve", "auth.fill"),
            ("accept-edits", "auth.basic"),
        ] {
            set_mode(&core.shared, mode);
            let before = executed(&seen).len();
            let error = prepare(&core.shared, "s", request(action, true), None)
                .await
                .err();
            if executed(&seen).len() != before + 1
                || !error.is_some_and(|text| text.contains("No vault is connected"))
            {
                failures.push(format!("{profile} {mode} {action}: not sent as before"));
            }
        }
        // The current extension reports the check: the preflight is sent, as before.
        set_mode(&core.shared, "accept-edits");
        *capabilities.lock().unwrap() = vec!["login.targets.v1"];
        let before = executed(&seen).len();
        let error = prepare(&core.shared, "s", request("auth.fill", true), None)
            .await
            .err();
        if executed(&seen).len() != before + 1
            || !error.is_some_and(|text| text.contains("No vault is connected"))
        {
            failures.push(format!(
                "{profile}: a checking extension was not sent the call"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    core.shutdown().await;
}

/// Firefox and Safari ship with the app, whose helper checks the target: no extension capability is needed there.
#[cfg(any(feature = "your-firefox", feature = "your-safari"))]
#[tokio::test]
async fn firefox_and_safari_sign_in_without_the_extension_capability() {
    let core = super::super::read_consent_tests::core("login-targets-shipped").await;
    let seen = super::super::test_support::answering_with_extension(
        &core.shared,
        Arc::new(Mutex::new(Vec::new())),
        vault_required,
    );
    set_mode(&core.shared, "accept-edits");
    for profile in profiles()
        .into_iter()
        .filter(|profile| profile.starts_with("firefox:") || profile.starts_with("safari:"))
    {
        select_profile(&core.shared, profile);
        let before = executed(&seen).len();
        let error = prepare(&core.shared, "s", request("auth.fill", true), None)
            .await
            .err();
        assert!(
            executed(&seen).len() == before + 1
                && error.is_some_and(|text| text.contains("No vault is connected")),
            "{profile}: the checked preflight was not sent"
        );
    }
    core.shutdown().await;
}

/// Only this call's own connected session and profile count: another profile's capability, a disconnected row, and a
/// status that cannot be read all leave the extension unproven.
#[tokio::test]
async fn only_this_sessions_connected_extension_can_vouch_for_the_target_check() {
    let core = super::super::read_consent_tests::core("login-targets-status").await;
    select_profile(&core.shared, "chrome:p");
    set_mode(&core.shared, "accept-edits");
    let statuses = [
        json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:q","connected":true,"extensionCapabilities":["login.targets.v1"]},
                        {"profileId":"chrome:p","connected":true,"extensionCapabilities":[]}]}}),
        json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:p","connected":false,"extensionCapabilities":["login.targets.v1"]}]}}),
        json!({"structuredContent":{"sessions":[{"sessionId":"other","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:p","connected":true,"extensionCapabilities":["login.targets.v1"]}]}}),
        json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"chrome:p"}],
            "profiles":[{"profileId":"chrome:p","connected":true,"extensionCapabilities":"login.targets.v1"}]}}),
        json!({"structuredContent":{"revision":1,"pendingProfiles":[]}}),
        json!({"isError":true,"content":[]}),
    ];
    for status in statuses {
        let shown = status.clone();
        let seen = super::super::test_support::answering(&core.shared, move |tool, args| {
            if tool == "chrome_status" {
                shown.clone()
            } else {
                vault_required(tool, args)
            }
        });
        let answer = prepare(&core.shared, "s", request("auth.fill", true), None)
            .await
            .expect("an unproven extension is answered, not failed")
            .await
            .expect("the refusal is a result");
        assert_eq!(
            answer["vwMcpResult"]["structuredContent"]["error"]["code"],
            "EXTENSION_UPDATE_REQUIRED",
            "{status}: {answer}"
        );
        assert!(
            executed(&seen).is_empty(),
            "{status}: the helper was sent a call"
        );
    }
    core.shutdown().await;
}

/// Two chats on two Chrome profiles whose extensions differ: each sign-in is judged by its own session's profile.
#[tokio::test]
async fn each_chat_is_judged_by_its_own_browser_profile() {
    let core = super::super::read_consent_tests::core("login-targets-two-profiles").await;
    super::super::test_support::chat(&core.shared, "other");
    select_profile(&core.shared, "chrome:p");
    core.shared
        .chrome_control
        .work
        .lock()
        .unwrap()
        .open("t2", "other", "active", "chrome:q", None);
    core.shared
        .chrome_control
        .tasks
        .lock()
        .unwrap()
        .insert("t2".into(), "other".into());
    set_mode(&core.shared, "accept-edits");
    core.shared.access.observe_request(
        "session/agent/update",
        "other",
        &json!({"agentName":"accept-edits"}),
    );
    let status = json!({"structuredContent":{"sessions":[
            {"sessionId":"t","profileId":"chrome:p"},{"sessionId":"t2","profileId":"chrome:q"}],
        "profiles":[
            {"profileId":"chrome:p","connected":true,"extensionCapabilities":["fields.protected.v1"]},
            {"profileId":"chrome:q","connected":true,"extensionCapabilities":["login.targets.v1"]}]}});
    let seen = super::super::test_support::answering(&core.shared, move |tool, args| {
        if tool == "chrome_status" {
            status.clone()
        } else {
            vault_required(tool, args)
        }
    });
    // The chat whose profile has the older extension is refused and nothing is sent for it.
    let answer = prepare(&core.shared, "s", request("auth.fill", true), None)
        .await
        .expect("an old extension is answered, not failed")
        .await
        .expect("the refusal is a result");
    assert_eq!(
        answer["vwMcpResult"]["structuredContent"]["error"]["code"], "EXTENSION_UPDATE_REQUIRED",
        "{answer}"
    );
    assert_eq!(executed(&seen).len(), 0);
    // The other chat's profile has the checking extension: its preflight is sent, whatever the first chat's profile has.
    let mut args = request("auth.fill", true);
    args["sessionId"] = json!("t2");
    let error = prepare(&core.shared, "other", args, None).await.err();
    assert!(
        error
            .as_ref()
            .is_some_and(|text| text.contains("No vault is connected")),
        "the second chat's preflight was not sent: {error:?}"
    );
    assert_eq!(executed(&seen).len(), 1);
    core.shutdown().await;
}

#[path = "login_store_tests.rs"]
mod store_tests;
