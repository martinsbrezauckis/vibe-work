//! Connected-extension discovery tests for the gateway and action tier table; no browser or UI required.
use serde_json::json;
use vw_ask::chrome::Tier;

const ACTIONS: &[&str] = &[
    "clipboard.read",
    "clipboard.write",
    "network.intercept",
    "tabs.emulate",
    "files.wait_download",
];

#[test]
fn window_close_uses_the_same_cumulative_browsing_tier_in_every_browser() {
    let args = json!({"action":"window.close","args":{}});
    assert_eq!(
        super::mapping::required("chrome_execute", &args),
        Some(Tier::AcceptEdits)
    );
    assert_eq!(
        super::builtin::required(&json!({"action":"window.close"})),
        Some(Tier::AcceptEdits)
    );
    for mode in ["accept-edits", "auto-approve"] {
        assert_eq!(
            super::mapping::approval_tier(Some(mode), "chrome_execute", &args),
            None
        );
    }
    for profile in ["chrome:p", "edge:p", "safari:p", "firefox:agent"] {
        let mut data = json!({"profileId":profile,"connected":true,"features":["window.close"]});
        assert!(super::capabilities::supports(&data, "window.close"));
        data["features"] = json!([]);
        assert!(!super::capabilities::supports(&data, "window.close"));
    }
}

#[test]
fn accept_edits_sends_forms_without_cards_and_keeps_upload_cards() {
    for args in [
        json!({"action":"files.upload","args":{}}),
        json!({"action":"files.drop","args":{}}),
    ] {
        let action = args["action"].as_str().unwrap();
        assert_eq!(
            super::mapping::approval_tier(Some("accept-edits"), "chrome_execute", &args),
            Some(Tier::AcceptEdits),
            "{action}"
        );
        assert_eq!(
            super::mapping::approval_tier(Some("auto-approve"), "chrome_execute", &args),
            None,
            "{action} in Full access"
        );
    }
    for args in [
        json!({"action":"page.commit","args":{}}),
        json!({"action":"page.dialog.accept","args":{}}),
    ] {
        for mode in ["accept-edits", "auto-approve"] {
            assert_eq!(
                super::mapping::approval_tier(Some(mode), "chrome_execute", &args),
                None,
                "{mode}: {args}"
            );
        }
    }
    for action in ["page.type", "page.insert_text", "page.select", "page.check"] {
        let args = json!({"action":action,"args":{}});
        assert_eq!(
            super::mapping::approval_tier(Some("accept-edits"), "chrome_execute", &args),
            None,
            "{action}"
        );
    }
}

#[test]
fn accept_edits_keeps_builtin_upload_card_without_typing_card() {
    for action in ["upload", "files.upload"] {
        assert_eq!(
            super::builtin::approval_tier(Some("accept-edits"), &json!({"action":action})),
            Some(Tier::AcceptEdits),
            "{action}"
        );
        assert_eq!(
            super::builtin::approval_tier(Some("auto-approve"), &json!({"action":action})),
            None
        );
    }
    for action in ["type", "form", "fill", "click", "page.dialog.accept"] {
        assert_eq!(
            super::builtin::approval_tier(Some("accept-edits"), &json!({"action":action})),
            None,
            "{action}"
        );
    }
}

#[test]
fn vault_sign_in_uses_its_person_and_site_grant_in_both_modes() {
    for mode in ["accept-edits", "auto-approve"] {
        for action in ["auth.fill", "auth.basic"] {
            let args = json!({"action":action,"args":{"ref":"login"}});
            assert_eq!(
                super::mapping::required("chrome_execute", &args),
                Some(Tier::AcceptEdits)
            );
            assert_eq!(
                super::mapping::approval_tier(Some(mode), "chrome_execute", &args),
                None
            );
        }
        for action in ["fill", "auth.basic"] {
            assert_eq!(
                super::builtin::approval_tier(Some(mode), &json!({"action":action})),
                None
            );
        }
    }
    assert!(!super::mapping::capabilities(Tier::AcceptEdits).contains(&"auth.secrets"));
}

#[test]
fn clipboard_readback_requires_the_mode_itself_to_be_full() {
    for action in [
        "clipboard.write_rich",
        "clipboard.read_rich",
        "clipboard.write",
    ] {
        let args = json!({"action":action,"args":{"mime":"text/html","text":"<p>Note</p>"}});
        for mode in ["ask", "accept-edits"] {
            assert!(
                super::mapping::check_full(Some(mode), "chrome_execute", &args).is_err(),
                "{mode} {action} returns actual clipboard content"
            );
            assert_eq!(
                super::mapping::approval_tier(Some(mode), "chrome_execute", &args),
                None
            );
        }
        assert!(super::mapping::check_full(Some("auto-approve"), "chrome_execute", &args).is_ok());
    }
}

#[test]
fn group_titles_use_the_shared_data_entry_tier() {
    for action in ["tabs.group", "tabs.group_update"] {
        let args = json!({"action":action,"args":{"title":"Research"}});
        for mode in ["accept-edits", "auto-approve"] {
            assert_eq!(
                super::mapping::approval_tier(Some(mode), "chrome_execute", &args),
                None,
                "{mode} {action}"
            );
        }
    }
    for args in [json!({}), json!({"groupId":12})] {
        assert_eq!(
            super::mapping::approval_tier(
                Some("accept-edits"),
                "chrome_execute",
                &json!({"action":"tabs.group","args":args})
            ),
            None
        );
    }
}

#[test]
fn open_tab_context_is_a_shared_read_and_requires_live_helper_support() {
    assert_eq!(
        super::mapping::required(
            "chrome_execute",
            &json!({"action":"tabs.pin","args":{"pinned":true}})
        ),
        Some(Tier::AcceptEdits)
    );
    assert_eq!(
        super::mapping::required(
            "chrome_execute",
            &json!({"action":"tabs.context","args":{}})
        ),
        Some(Tier::AcceptEdits)
    );
    for profile in ["chrome:p", "edge:p", "safari:p", "firefox:agent"] {
        let mut data = json!({"profileId":profile,"connected":true,"features":["tabs.context"]});
        assert!(super::capabilities::supports(&data, "tabs.context"));
        data["features"] = json!([]);
        assert!(!super::capabilities::supports(&data, "tabs.context"));
    }
}

#[tokio::test]
async fn extension_actions_are_offered_only_by_a_connected_supporting_profile() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    for supported in [false, true] {
        let mut reply = json!({"structuredContent":{
            "profiles":[{"profileId":"p","connected":true,"features":ACTIONS,
                "extensionVersion":if supported {json!("0.1.6")} else {json!(null)},
                "extensionCapabilities":if supported {json!(ACTIONS)} else {json!([])}}],
            "capabilities":{"actions":ACTIONS.iter().map(|a|json!({"action":a})).collect::<Vec<_>>()}
        }});
        super::check::annotate_modes(
            &fixture.core.shared,
            "s",
            "chrome_status",
            &serde_json::Value::Null,
            &mut reply,
        );
        let rows = reply["structuredContent"]["capabilities"]["actions"]
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), if supported { 5 } else { 0 }, "{reply}");
        assert_eq!(
            reply["structuredContent"]["profiles"][0]["features"]
                .as_array()
                .unwrap()
                .len(),
            rows.len()
        );
    }
    fixture.finish().await;
}

#[tokio::test]
async fn execution_rechecks_support_for_this_session_and_keeps_old_permission_names() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let core = crate::offline_core::start_with("chrome-extension-support", |config, dir| {
        config.chrome_control.package = Some(dir.join("chrome-package"));
    })
    .await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"s"},"history":[],"turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    shared.access.observe_request(
        "session/agent/update",
        "s",
        &json!({"agentName":"auto-approve"}),
    );
    shared
        .chrome_control
        .tasks
        .lock()
        .unwrap()
        .insert("t".into(), "s".into());
    let live = Arc::new(AtomicBool::new(false));
    let source = live.clone();
    let seen = super::test_support::answering(shared, move |name, _| {
        if name == "chrome_status" {
            json!({"structuredContent":{"sessions":[{"sessionId":"t","profileId":"p"}],
                "profiles":[{"profileId":"p","connected":source.load(Ordering::SeqCst),
                    "extensionVersion":"0.1.6","features":ACTIONS,"extensionCapabilities":ACTIONS}]}})
        } else {
            json!({"structuredContent":{"status":"completed"}})
        }
    });
    for supported in [false, true, false] {
        live.store(supported, Ordering::SeqCst);
        for action in ACTIONS {
            let result = super::gateway::call(
                shared,
                "s",
                "chrome_execute",
                json!({"sessionId":"t","action":action,"args":{}}),
            )
            .await;
            assert_eq!(result.is_ok(), supported, "{action}: {result:?}");
            if let Err(reason) = result {
                assert!(
                    reason.contains("does not report") && reason.contains("chrome_status"),
                    "{reason}"
                );
            }
        }
    }
    super::gateway::call(
        shared,
        "s",
        "chrome_execute",
        json!({"sessionId":"t","action":"page.read","args":{}}),
    )
    .await
    .unwrap();
    let sent = seen.lock().unwrap().clone();
    let old = sent
        .iter()
        .find(|(name, args)| name == "chrome_execute" && args["action"] == "page.read")
        .unwrap();
    for cap in [
        "clipboard.read",
        "clipboard.write",
        "network.intercept",
        "tabs.emulate",
    ] {
        assert!(
            !old.1["_approvedCapabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(cap))
        );
    }
    assert_eq!(
        sent.iter()
            .filter(|(name, args)| name == "chrome_execute" && args["action"] != "page.read")
            .count(),
        5
    );
    core.shutdown().await;
}

#[test]
fn disconnected_mixed_and_partial_profiles_never_imply_support() {
    let full = json!({"profileId":"new","connected":true,"extensionVersion":"0.1.6","extensionCapabilities":ACTIONS,"features":ACTIONS});
    for action in ACTIONS {
        assert!(super::capabilities::supports(&full, action));
        for field in [
            "connected",
            "extensionVersion",
            "extensionCapabilities",
            "features",
        ] {
            let mut partial = full.clone();
            partial.as_object_mut().unwrap().remove(field);
            assert!(
                !super::capabilities::supports(&partial, action),
                "{field}: {partial}"
            );
        }
    }
    let mut partial = full.clone();
    partial["extensionCapabilities"] = json!(["clipboard.write"]);
    assert!(super::capabilities::supports(&partial, "clipboard.write"));
    assert!(!super::capabilities::supports(&partial, "clipboard.read"));
}

/// The agent-facing schema states the page.read defaults the gateway really sends, and every other schema field
/// equals the helper's. The helper's own page.read defaults are larger; the app always sends its own, so the
/// comparison applies the app's values to the helper side. The released helper path comes from `VW_CHROME_CATALOG`.
#[test]
fn app_action_schemas_match_the_helper_catalog() {
    let catalog: serde_json::Value =
        serde_json::from_str(include_str!("action_catalog.json")).unwrap();
    assert_eq!(
        catalog["actions"].as_array().unwrap().len(),
        ACTIONS.len() + 5
    );
    let read = catalog["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "page.read")
        .unwrap();
    assert_eq!(
        read["inputSchema"]["properties"]["limit"]["default"],
        json!(super::output::READ_DEFAULT_LIMIT)
    );
    assert_eq!(
        read["inputSchema"]["properties"]["maxBytes"]["default"],
        json!(super::output::READ_DEFAULT_MAX_BYTES)
    );
    if let Ok(path) = std::env::var("VW_CHROME_CATALOG") {
        let helper: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        for row in catalog["actions"].as_array().unwrap() {
            let source = helper["actions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["id"] == row["id"]);
            let Some(source) = source else {
                assert_eq!(
                    row["id"], "page.find",
                    "only find may be absent in the old helper"
                );
                continue;
            };
            let mut schema = source["inputSchema"].clone();
            if row["id"] == "page.find" {
                schema["properties"]["limit"]["default"] = json!(5);
            }
            if row["id"] == "page.read" {
                schema["properties"]["maxChars"]["default"] =
                    json!(super::output::READ_DEFAULT_MAX_CHARS);
                schema["properties"]["limit"]["default"] = json!(super::output::READ_DEFAULT_LIMIT);
                schema["properties"]["maxBytes"]["default"] =
                    json!(super::output::READ_DEFAULT_MAX_BYTES);
            }
            let mut expected = row["inputSchema"].clone();
            // Schema overrides must not invent arguments when the pinned helper still has the old contract.
            expected["properties"]
                .as_object_mut()
                .unwrap()
                .retain(|key, _| schema["properties"].get(key).is_some());
            for value in [&mut expected, &mut schema] {
                for property in value["properties"].as_object_mut().unwrap().values_mut() {
                    property.as_object_mut().unwrap().remove("description");
                }
            }
            assert_eq!(expected, schema, "{}", row["id"]);
            assert_eq!(row["capability"], source["capability"]);
        }
    }
}

#[test]
fn another_connected_profile_does_not_offer_actions_for_this_chats_old_extension() {
    let mut result = json!({"structuredContent":{
        "profiles":[{"profileId":"old","connected":true,"features":["page.read"]},
            {"profileId":"new","connected":true,"extensionVersion":"0.1.6","features":ACTIONS,"extensionCapabilities":ACTIONS}],
        "capabilities":{"actions":[{"action":"page.read"},{"action":"clipboard.read"}]}
    }});
    super::capabilities::filter(&mut result, Some("old"));
    assert_eq!(
        result["structuredContent"]["capabilities"]["actions"],
        json!([{"action":"page.read"}])
    );
    assert_eq!(
        result["structuredContent"]["profiles"][1]["features"],
        json!(ACTIONS)
    );
}

#[test]
fn helper_screenshot_options_survive_the_app_catalog_overlay() {
    let row = json!({"action":"capture.screenshot","inputSchema":{"type":"object","properties":{"format":{"enum":["png","jpeg"]},"labels":{"type":"boolean"}}}});
    let mut result = json!({"structuredContent":{"profiles":[],"capabilities":{"actions":[row]}}});
    super::capabilities::filter(&mut result, None);
    assert_eq!(
        result["structuredContent"]["capabilities"]["actions"][0]["inputSchema"]["properties"]["labels"]
            ["type"],
        "boolean"
    );
}

#[test]
fn rich_clipboard_read_and_write_are_full_in_the_shared_policy() {
    for action in ["clipboard.read_rich", "clipboard.write_rich"] {
        assert_eq!(
            super::mapping::required(
                "chrome_execute",
                &json!({"action":action,"args":{"mime":"text/html"}})
            ),
            Some(Tier::FullAccess),
            "{action}"
        );
    }
}

// The built-in browser's download wait and the agent's catalog (pinned to the helper's source catalog above) agree.
#[test]
fn the_built_in_download_wait_matches_the_catalog() {
    let catalog: serde_json::Value =
        serde_json::from_str(include_str!("action_catalog.json")).unwrap();
    let row = catalog["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "files.wait_download")
        .unwrap();
    let timeout = &row["inputSchema"]["properties"]["timeoutMs"];
    assert_eq!(timeout["minimum"], vw_browser::downloads::WAIT_MIN_MS);
    assert_eq!(timeout["maximum"], vw_browser::downloads::WAIT_MAX_MS);
    let default = format!("default {}", vw_browser::downloads::WAIT_DEFAULT_MS);
    assert!(
        row["description"].as_str().unwrap().contains(&default),
        "{}",
        row["description"]
    );
}

#[test]
fn older_read_schemas_advertise_the_effective_app_inline_defaults() {
    let mut result = json!({"structuredContent":{
        "profiles":[{"profileId":"chrome:old","connected":true,"features":["page.read"],"extensionCapabilities":[]}],
        "capabilities":{"actions":[{"action":"page.read","description":"Older read options",
            "inputSchema":{"type":"object","properties":{
                "maxChars":{"type":"integer","default":800},
                "maxBytes":{"type":"integer","default":3000},
                "limit":{"type":"integer","default":32}
            }}}]}
    }});
    super::capabilities::filter(&mut result, Some("chrome:old"));
    let fields =
        &result["structuredContent"]["capabilities"]["actions"][0]["inputSchema"]["properties"];
    assert_eq!(fields["maxChars"]["default"], 10_000);
    assert_eq!(fields["maxBytes"]["default"], 10_000);
    assert_eq!(fields["limit"]["default"], 32);
    assert!(
        fields.get("includeText").is_none(),
        "older extensions do not gain options"
    );
}
