//! Browser authority from the current chat mode. Called at execution and by tool discovery.
//! No Chrome check opens a card or waits for a decision.
use super::browser_text::Fixed;
use crate::core::Shared;
use serde_json::{Value, json};
use std::sync::Arc;
use vw_ask::chrome::Tier;
use vw_platform::sync::LockRecover;

pub(crate) fn mode(shared: &Shared, session: &str) -> Option<String> {
    shared.store.view(session)?;
    let recorded = shared.access.remembered(session).or_else(|| {
        shared.store.runtime(session).and_then(|runtime| {
            runtime
                .pointer("/activeApprovalPolicy/name")
                .and_then(Value::as_str)
                .or_else(|| {
                    runtime
                        .pointer("/activeAgent/name")
                        .and_then(Value::as_str)
                        .and_then(|name| Tier::from_mode(name).map(|_| name))
                })
                .map(str::to_owned)
        })
    });
    // A missing or retired chat policy has Accept edits browser authority. Full access is
    // retained only when it was actually recorded for this chat.
    Some(
        vw_gate::saved_policy(recorded.as_deref().unwrap_or("accept-edits"))
            .unwrap_or("accept-edits")
            .to_owned(),
    )
}
/// Cached browser replies recheck the same Full-only site-secret boundary at consumption time.
pub(crate) fn check_full(
    shared: &Shared,
    session: &str,
    tool: &str,
    args: &Value,
) -> Result<(), String> {
    super::mapping::check_full(mode(shared, session).as_deref(), tool, args)
}
/// A mode reduction revokes the helper lease, including already-installed request rules and emulation.
pub(crate) fn mode_changed(shared: &Shared, session: &str, before: Option<&str>) {
    // The hook after a chat's mode changes (mode switch, runtime update, model choice): a running job that the mode
    // no longer allows checks again at once. A chat load wakes the same waits in `sessions`.
    crate::stops::conditions_changed(shared);
    let old = before.and_then(Tier::from_mode);
    let now = mode(shared, session).as_deref().and_then(Tier::from_mode);
    if old.is_some() && now < old {
        if let Some(hub) = &shared.preview {
            let mut withdrawn = hub.service.cancel_browser_wait(session);
            for tab in hub.service.tabs(session) {
                if matches!(
                    tab.owner_kind,
                    Some(
                        vw_preview::PageTabOwner::Agent
                            | vw_preview::PageTabOwner::DelegatedToAgent
                    )
                ) {
                    withdrawn |= hub.service.cancel_browser_wait(&tab.page_key);
                }
            }
            if withdrawn {
                let _ = shared.store.apply(vw_session::Notification::new(
                    "warning",
                    json!({"sessionId":session,"warning":{"code":"browser_wait_mode_lowered",
                        "message":vw_vocabulary::texts::BROWSER_WAITING_MODE_LOWERED}}),
                ));
            }
        }
        // Ended on purpose (the lower mode must not keep the higher one's lease or installed rules), never silently:
        // the agent's next call says why, the person gets a chat notice; the tabs stay open.
        let ended = shared
            .chrome_control
            .work
            .lock_or_recover()
            .lower_mode(session);
        super::end_chat(shared, session, false);
        for browser in ended {
            let message = vw_vocabulary::texts::BROWSER_SESSION_MODE_LOWERED
                .replace("{browser}", browser.name());
            let _ = shared.store.apply(vw_session::Notification::new(
                "warning",
                json!({"sessionId":session,"warning":{"code":"browser_mode_lowered","message":message}}),
            ));
        }
    }
}
/// Whether the session's current mode has a browser tier (tests; the tool list itself is `gateway::list`).
#[cfg(test)]
pub(crate) fn available(shared: &Shared, session: &str) -> bool {
    shared.chrome_control.enabled()
        && mode(shared, session)
            .as_deref()
            .and_then(Tier::from_mode)
            .is_some()
}
pub(super) fn authorize(
    shared: &Shared,
    session: &str,
    tool: &str,
    args: &Value,
) -> Result<Tier, String> {
    let browser = super::agent_browser::selected(shared, session, tool, args);
    authorize_mode(shared, session, tool, args, None).map_err(|reason| browser.text(&reason))
}
pub(super) fn authorize_read(
    shared: &Shared,
    session: &str,
    tool: &str,
    args: &Value,
    consent: Option<&super::read_consent::Consent>,
) -> Result<Tier, String> {
    let browser = super::agent_browser::selected(shared, session, tool, args);
    authorize_mode(
        shared,
        session,
        tool,
        args,
        consent.map(|consent| consent.0),
    )
    .map_err(|reason| browser.text(&reason))
}
fn authorize_mode(
    shared: &Shared,
    session: &str,
    tool: &str,
    args: &Value,
    consent: Option<Tier>,
) -> Result<Tier, String> {
    if tool == "chrome_execute" || tool == "chrome_session" && args["action"] == "open" {
        if (tool != "chrome_execute"
            || super::gateway::validate_session(shared, session, tool, args).is_ok())
            && let Some(profile) = super::receipt::profile(shared, tool, args)
            && ![
                "chrome",
                "edge",
                "safari",
                "firefox",
                vw_vocabulary::texts::CHROME_NAME,
                vw_vocabulary::texts::EDGE_NAME,
            ]
            .contains(&profile.as_str())
        {
            super::profiles::check(&shared.chrome_control, &profile)?;
            super::profile_bindings::check_agent(&shared.chrome_control, session, &profile)?;
        }
        crate::browser_handover::check(shared, session)?;
    }
    let Some(view) = shared.store.view(session) else {
        return Err(
            "Not run: this chat is not open. Open the chat in Vibe Work, then try again.".into(),
        );
    };
    if view.state["session"]["parentSessionId"]
        .as_str()
        .is_some_and(|id| !id.is_empty())
    {
        return Err(subagent_reason(super::agent_browser::selected(
            shared, session, tool, args,
        )));
    }
    let closing = tool == "chrome_session" && args["action"] == "close_browser";
    if !closing && !super::agent_browser::selected(shared, session, tool, args).enabled(shared) {
        let browser = super::agent_browser::selected(shared, session, tool, args);
        return Err(super::availability::reason(&browser.addon(shared), browser));
    }
    let mode = mode(shared, session).ok_or_else(|| {
        "Not run: this chat's access mode is unavailable. Ask the user to choose an available chat mode, then try again.".to_owned()
    })?;
    let tier = Tier::from_mode(&mode).ok_or_else(|| {
        mode_refusal(
            super::agent_browser::selected(shared, session, tool, args).name(),
            Tier::AcceptEdits,
            &mode,
        )
    })?;
    super::mapping::check_full(Some(&mode), tool, args)?;
    let required = (if closing {
        Some(Tier::AcceptEdits)
    } else {
        super::mapping::required(tool, args)
    }).ok_or_else(|| {
        let browser = super::agent_browser::selected(shared, session, tool, args);
        match super::mapping::action(tool, args).as_str() {
            "client.selection" => Fixed::SelectionFromUser.text(browser),
            "page.dragdrop" => "Not run: page.dragdrop is a permission name. Use page.drag; ask chrome_status for its schema.".to_owned(),
            _ => Fixed::UnknownAction.text(browser),
        }
    })?;
    let authority = tier.max(consent.unwrap_or(tier));
    if consent.is_none() && tier == Tier::AcceptEdits && super::mapping::retained_card(tool, args) {
        return Err(format!(
            "Not run: {} needs an approval card in {}.",
            super::mapping::action(tool, args),
            vw_vocabulary::label("accessModes", "accept-edits")
        ));
    }
    if required > authority {
        let action = super::mapping::action(tool, args);
        let action = if action == "page.commit" {
            "sending this form"
        } else {
            action.as_str()
        };
        return Err(mode_refusal(action, required, &mode));
    }
    Ok(authority)
}

/// One diagnosis and next step for local and helper-reported browser mode refusals.
pub(crate) fn mode_refusal(action: &str, required: Tier, mode: &str) -> String {
    let label = vw_vocabulary::label("accessModes", mode);
    format!(
        "Not run: {action} needs {}; this chat is in {label}. Use an allowed action or ask the user to change the chat mode.",
        required.required_label()
    )
}

fn subagent_reason(browser: super::agent_browser::Browser) -> String {
    use vw_agent_tools::wire::tools;
    format!(
        "Not run: subagents cannot use {}. Use Vibe Work's built-in browser ({} / {}) instead, or ask the main chat for steps in {}.",
        browser.name(),
        tools::BROWSER_READ,
        tools::BROWSER_ACT,
        browser.name()
    )
}
/// `chrome_status`'s action list: each action says whether this chat's current mode allows it, and if not, the modes
/// that would. Read at each call, so a mode change shows at once; the call-time [`authorize`] stays the authority.
pub(super) fn annotate_modes(
    shared: &Shared,
    session: &str,
    tool: &str,
    args: &Value,
    result: &mut Value,
) {
    if tool != "chrome_status" {
        return;
    }
    super::profile_agent::names(&shared.chrome_control, result);
    // The profile the agent asked about decides the advertised actions; the chat's own selection is only
    // the default for a status call that names none (an unselected but connected Safari must still list its actions).
    let selected_profile = requested_profile(args, result).or_else(|| {
        shared
            .chrome_control
            .chat_profiles
            .lock_or_recover()
            .get(session)
            .cloned()
    });
    super::capabilities::filter(result, selected_profile.as_deref());
    let tier = mode(shared, session).as_deref().and_then(Tier::from_mode);
    // Older helpers can return delivery events or permission names among executable features.
    let known = |action: &Value| {
        super::mapping::required("chrome_execute", &json!({"action":action})).is_some()
    };
    if let Some(profiles) = result["structuredContent"]["profiles"].as_array_mut() {
        // The helper retains disconnected identities for silent reconnect. They are not current choices;
        // a deleted Chrome profile cannot reconnect, and its old ID must not confuse the agent's list.
        // This is a projection only: never erase a pairing just because a browser is not running.
        profiles.retain(|profile| profile["connected"] != false);
        for profile in profiles {
            if let Some(features) = profile["features"].as_array_mut() {
                features.retain(known);
            }
        }
    }

    // Always-on legacy address policy, and whether the running helper acknowledged it.
    if result["structuredContent"].is_object() {
        if shared.chrome_control.config.available() {
            let browser = super::agent_browser::selected(shared, session, tool, &json!({}));
            let addon = browser.addon(shared);
            result["structuredContent"]["addon"] = json!({
                "state":addon.label, "stateCode":addon.state, "instruction":addon.instruction,
                "extensionVersion":addon.extension_version,
            });
        }
        result["structuredContent"]["chromeExtensionStore"] =
            json!(super::commands::extension_store(shared));
    }
    let Some(rows) = result["structuredContent"]["capabilities"]["actions"].as_array_mut() else {
        return;
    };
    rows.retain(|row| known(&row["action"]));
    for row in rows {
        // Approval and mode annotations belong to this live chat, not to an old helper snapshot.
        if let Some(row) = row.as_object_mut() {
            row.remove("approvalRequired");
            row.remove("needs");
        }
        let action = row["action"].as_str().unwrap_or_default().to_owned();
        // page.key's tier depends on the key: navigation keys (Tab, Escape, arrows…) are marked; typing keys are noted.
        let args = if action == "page.key" {
            json!({"key":"Tab"})
        } else {
            json!({})
        };
        let request = json!({"action":action,"args":args});
        let Some(needed) = super::mapping::required("chrome_execute", &request) else {
            continue;
        };
        let allowed = tier.is_some_and(|tier| needed <= tier);
        row["allowedInThisMode"] = json!(allowed);
        let consent = super::mapping::approval_tier(
            mode(shared, session).as_deref(),
            "chrome_execute",
            &request,
        )
        .is_some();
        if consent {
            row["approvalRequired"] = json!(true);
        } else if !allowed {
            row["needs"] = json!(needed.required_label());
        }
        if action == "page.key" && tier.is_none_or(|tier| tier < Tier::AcceptEdits) {
            row["typingKeysNeed"] = json!(Tier::AcceptEdits.required_label());
        }
    }
}
/// The `profileId` of a status request. A bare browser name (`safari`) means that browser's one connected
/// profile; an id that matches nothing stays as asked, so no other profile's actions are shown for it.
fn requested_profile(args: &Value, result: &Value) -> Option<String> {
    let asked = args["profileId"].as_str().filter(|id| !id.is_empty())?;
    let profiles = result["structuredContent"]["profiles"].as_array()?;
    let mut named = profiles
        .iter()
        .filter_map(|p| p["profileId"].as_str())
        .filter(|id| {
            id.split_once(':')
                .is_some_and(|(browser, _)| browser == asked)
        });
    match (named.next(), named.next()) {
        (Some(only), None) if !asked.contains(':') => Some(only.to_owned()),
        _ => Some(asked.to_owned()),
    }
}
/// A subagent never drives an external browser session, also not through a path that asks the person first
/// (the Accept-edits `close_browser` card). One rule for `check` and every early card preparation.
pub(crate) fn refuse_child_source(
    shared: &Arc<Shared>,
    source: &str,
    parent: &str,
    session: &str,
    tool: &str,
    input: &Value,
) -> Result<(), String> {
    let child = (!parent.is_empty() && parent != source)
        || shared.store.view(source).is_some_and(|view| {
            view.state["session"]["parentSessionId"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        });
    if child {
        let browser = super::agent_browser::selected(shared, session, tool, input);
        return Err(subagent_reason(browser));
    }
    Ok(())
}

pub(crate) fn check(shared: &Arc<Shared>, args: &Value) -> Value {
    let source = args["sessionId"].as_str().unwrap_or_default();
    let session = args["sessionId"].as_str().unwrap_or_default();
    let session = if shared.store.view(session).is_some() {
        session
    } else {
        args["parentSessionId"].as_str().unwrap_or(session)
    };
    let tool = args["toolName"]
        .as_str()
        .unwrap_or_default()
        .strip_prefix("mcp_vw.")
        .unwrap_or(args["toolName"].as_str().unwrap_or_default());
    // Without the package every Chrome tool is refused here too, with the same sentence as the tool itself.
    if !shared.chrome_control.config.available() {
        let browser = super::agent_browser::selected(shared, session, tool, &args["toolInput"]);
        return json!({"decision":"deny","reason":Fixed::Unavailable.text(browser)});
    }
    let parent = args["parentSessionId"].as_str().unwrap_or_default();
    if let Err(reason) =
        refuse_child_source(shared, source, parent, session, tool, &args["toolInput"])
    {
        return json!({"decision":"deny","reason":reason});
    }
    // Execute performs the tier check itself so the refusal reaches the model as a tool receipt.
    if tool == "chrome_execute" {
        return json!({"decision":"allow"});
    }
    match authorize(shared, session, tool, &args["toolInput"]) {
        Ok(_) => json!({"decision":"allow"}),
        Err(reason) => json!({"decision":"deny","reason":reason}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn sendfree_mode_retired_runtime_maps_to_accept_edits() {
        let core = crate::offline_core::start("chrome-current-policy-runtime").await;
        let shared = &core.shared;
        let _ = shared
            .store
            .load(
                json!({"session":{"id":"s"},"history":[],"turns":[]}),
                vw_session::LoadKind::New,
            )
            .unwrap();
        let _ = shared.store.apply(vw_session::Notification::new(
            "runtime/updated",
            json!({"sessionId":"s","runtime":{"activeAgent":{"name":"default"},
                "activeApprovalPolicy":{"name":"ask"}}}),
        ));
        assert_eq!(mode(shared, "s").as_deref(), Some("accept-edits"));
        core.shutdown().await;
    }

    #[tokio::test]
    async fn sendfree_mode_missing_defaults_to_accept_edits_for_browser_actions() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        fixture.load("s", &fixture.root.join("work"), &[], true);
        fixture.load("other", &fixture.root.join("other"), &[], true);
        assert_eq!(mode(&fixture.core.shared, "closed"), None);
        assert_eq!(fixture.core.shared.access.remembered("s"), None);
        assert_eq!(
            mode(&fixture.core.shared, "s").as_deref(),
            Some("accept-edits")
        );
        fixture.core.shared.access.observe_request(
            "session/approvalPolicy/update",
            "other",
            &json!({"approvalPolicy":"auto-approve"}),
        );
        assert_eq!(
            mode(&fixture.core.shared, "other").as_deref(),
            Some("auto-approve")
        );
        assert_eq!(
            mode(&fixture.core.shared, "s").as_deref(),
            Some("accept-edits")
        );
        fixture.finish().await;
    }

    #[tokio::test]
    async fn chrome_status_does_not_invent_an_unknown_store_state() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let mut reply = json!({"structuredContent":{"profiles":[]}});
        annotate_modes(
            &fixture.core.shared,
            "s",
            "chrome_status",
            &serde_json::Value::Null,
            &mut reply,
        );
        fixture.finish().await;
        assert_eq!(
            reply["structuredContent"].get("chromeExtensionStore"),
            Some(&Value::Null)
        );
    }
    #[tokio::test]
    async fn current_mode_controls_every_call_without_cards() {
        let core = crate::offline_core::start("chrome-current-mode").await;
        let shared = &core.shared;
        let _ = shared
            .store
            .load(
                json!({"session":{"id":"s"},"history":[],"turns":[]}),
                vw_session::LoadKind::New,
            )
            .unwrap();
        for (mode, allowed) in [
            ("accept-edits", true),
            ("auto-approve", true),
            ("accept-edits", true),
        ] {
            shared.access.observe_request(
                "session/approvalPolicy/update",
                "s",
                &json!({"approvalPolicy":mode}),
            );
            let typed = authorize(
                shared,
                "s",
                "chrome_execute",
                &json!({"action":"page.type"}),
            );
            assert_eq!(typed.is_ok(), allowed, "{mode}: {typed:?}");
            if !allowed {
                assert!(
                    typed
                        .unwrap_err()
                        .contains(&Tier::AcceptEdits.required_label())
                );
            }
            assert_eq!(shared.asks.list(), [] as [vw_ask::Ask; 0]);
        }
        {
            let mode = "future-policy";
            shared.access.observe_request(
                "session/approvalPolicy/update",
                "s",
                &json!({"approvalPolicy":mode}),
            );
            assert_eq!(super::mode(shared, "s").as_deref(), Some("accept-edits"));
            assert!(available(shared, "s"));
            assert!(authorize(shared, "s", "chrome_status", &json!({})).is_ok());
            assert_eq!(shared.asks.list(), [] as [vw_ask::Ask; 0]);
        }
        core.shutdown().await;
    }

    /// The action list reports whether typing is allowed in this chat's current access mode, so callers can
    /// distinguish a permitted key from one that would be refused at the call.
    #[tokio::test]
    async fn the_action_list_says_what_this_chats_current_mode_allows() {
        let core = crate::offline_core::start_with("chrome-status-modes", |config, dir| {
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
        let _seen = super::super::test_support::answering(shared, |_, _| {
            json!({"isError":false,"content":[{"type":"text","text":"status"}],"structuredContent":{"capabilities":{
                "actions":[{"action":"page.read"},{"action":"page.type"},{"action":"raw.execute"},{"action":"page.key"}]}}})
        });
        for (mode, typing, script) in [("accept-edits", true, false), ("auto-approve", true, true)]
        {
            shared.access.observe_request(
                "session/approvalPolicy/update",
                "s",
                &json!({"approvalPolicy":mode}),
            );
            let status = super::super::gateway::call(shared, "s", "chrome_status", json!({}))
                .await
                .unwrap();
            let rows =
                status["vwMcpResult"]["structuredContent"]["untrustedPageContent"]["capabilities"]
                    ["actions"]
                    .as_array()
                    .unwrap()
                    .clone();
            let row = |id: &str| rows.iter().find(|r| r["action"] == id).unwrap().clone();
            assert_eq!(row("page.read")["allowedInThisMode"], true, "{mode}");
            assert_eq!(row("page.type")["allowedInThisMode"], typing, "{mode}");
            assert_eq!(row("raw.execute")["allowedInThisMode"], script, "{mode}");
            if !typing {
                assert_eq!(
                    row("page.type")["needs"],
                    Tier::AcceptEdits.required_label()
                );
            }
            if !script {
                assert_ne!(row("raw.execute")["approvalRequired"], true);
                assert_eq!(
                    row("raw.execute")["needs"],
                    Tier::FullAccess.required_label()
                );
            }
            assert!(row("page.read").get("needs").is_none());
            // Navigation keys such as Tab and Escape are available; keys that type state their required mode.
            assert_eq!(row("page.key")["allowedInThisMode"], true, "{mode}");
            assert_eq!(
                row("page.key").get("typingKeysNeed").cloned(),
                (!typing).then(|| json!(Tier::AcceptEdits.required_label())),
                "{mode}"
            );
            // The model reads the text part: the same facts are there.
            let text = status["vwMcpResult"]["content"][0]["text"]
                .as_str()
                .unwrap();
            assert!(text.contains("allowedInThisMode"), "{text}");
        }
        core.shutdown().await;
    }
}

#[cfg(test)]
mod unsupported_tests {
    use super::*;

    #[tokio::test]
    async fn older_helpers_cannot_advertise_unmapped_actions() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let mut reply = json!({"structuredContent":{
            "profiles":[{"features":["client.selection","page.dragdrop","page.drag","page.read"]}],
            "capabilities":{"actions":[{"action":"client.selection"},{"action":"page.dragdrop"},{"action":"page.drag"}]}
        }});
        annotate_modes(
            &fixture.core.shared,
            "s",
            "chrome_status",
            &serde_json::Value::Null,
            &mut reply,
        );
        assert_eq!(
            reply["structuredContent"]["profiles"][0]["features"],
            json!(["page.drag", "page.read"])
        );
        assert_eq!(
            reply["structuredContent"]["capabilities"]["actions"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        fixture.finish().await;
    }

    #[tokio::test]
    async fn delivery_events_and_permission_names_explain_the_supported_route() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let shared = &fixture.core.shared;
        let _ = shared
            .store
            .load(
                json!({"session":{"id":"s"},"history":[],"turns":[]}),
                vw_session::LoadKind::New,
            )
            .unwrap();
        shared.access.observe_request(
            "session/approvalPolicy/update",
            "s",
            &json!({"approvalPolicy":"auto-approve"}),
        );
        for (action, reason, instruction) in [
            ("client.selection", "user", "Ask Vibe Work"),
            ("page.dragdrop", "permission", "page.drag"),
        ] {
            let error =
                authorize(shared, "s", "chrome_execute", &json!({"action":action})).unwrap_err();
            assert!(
                error.contains(reason) && error.contains(instruction),
                "{error}"
            );
        }
        fixture.finish().await;
    }
}

#[cfg(test)]
#[path = "status_profile_request_tests.rs"]
mod status_profile_request_tests;

#[cfg(test)]
#[path = "check_subagent_tests.rs"]
mod subagent_tests;
