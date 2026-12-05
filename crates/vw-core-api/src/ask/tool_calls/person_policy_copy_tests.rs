//! Exact person-rule copy at the hook, command reply, snapshot and event boundaries.
//! Uses isolated cores and Vibe's recorded Never receipt shape; never executes a push.
use super::*;
use crate::event::{CoreEvent, SessionChange};

fn push_never() -> String {
    format!(
        "Not run: your rule for \"{}\" says Never.",
        vw_vocabulary::own_tools::PUSH
    )
}

fn push_receipt() -> Value {
    let error = json!({"code":"tool_denied", "message":"Tool 'vw_push' is permanently disabled"});
    json!({"id":"push", "type":"effect", "sessionId":"chat", "generationStatus":"completed",
        "detail":{"kind":"tool", "toolName":"mcp_vw.push", "input":{"branch":"main"}},
        "state":{"status":"failed", "approvalSource":"never", "approvalType":"never", "decision":"skip",
            "error":error, "outputText":"", "output":{"type":"failure", "error":error},
            "display":{"message":"Tool 'vw_push' is permanently disabled", "success":false}}})
}

fn assert_plain(entry: &Value) {
    let expected = push_never();
    assert_eq!(entry["state"]["error"]["message"], expected);
    assert_eq!(entry["state"]["output"]["error"]["message"], expected);
    assert_eq!(entry["state"]["display"]["message"], expected);
    assert_eq!(entry["state"]["outputText"], expected);
    assert_eq!(entry["state"]["status"], "failed");
    assert_eq!(entry["state"]["error"]["code"], "tool_denied");
    assert_eq!(entry["state"]["approvalSource"], "never");
    assert_eq!(entry["state"]["decision"], "skip");
}

#[tokio::test]
async fn rulecopy_native_never_names_write_file_in_both_modes_and_lifecycles() {
    let f = crate::feature_test_core::Fixture::new().await;
    let project = f.root.join("project");
    f.load("new", &project, &[], true);
    f.load("resumed", &project, &[], false);
    std::fs::write(
        f.core.shared.instructions.own_home.join("config.toml"),
        "[tools.write_file]\npermission='never'\n",
    )
    .unwrap();
    for mode in ["accept-edits", "auto-approve"] {
        for chat in ["new", "resumed"] {
            f.core.shared.access.observe_request(
                "session/agent/update",
                chat,
                &json!({"agentName":mode}),
            );
            let result = person_rule_in_hook(&f.core.shared, &json!({
                "session_id":chat, "tool_call_id":"write-call", "tool_name":"file_system.write_file",
                "tool_input":{"file_path":project.join("must-not-exist"), "content":"refused"}
            })).await;
            assert_eq!(
                result,
                Err("Not run: your rule for write_file says Never.".into()),
                "{mode}/{chat}"
            );
            assert_eq!(f.core.asks(), []);
            assert!(!project.join("must-not-exist").exists());
        }
    }
    f.finish().await;
}

#[tokio::test]
async fn rulecopy_vibe_never_push_is_plain_in_command_replies_and_snapshots() {
    let f = crate::feature_test_core::Fixture::new().await;
    let raw = push_receipt();
    for mode in ["accept-edits", "auto-approve"] {
        f.core.shared.access.observe_request(
            "session/agent/update",
            "chat",
            &json!({"agentName":mode}),
        );
        let state = json!({"session":{"id":"chat", "cwd":f.root}, "history":[raw], "turns":[]});
        let mut result = json!({"state":state});
        crate::sessions::project_result(
            &f.core.shared,
            "session/resume",
            &json!({"sessionId":"chat"}),
            &mut result,
        );
        assert_plain(&result["state"]["history"][0]);
        let _ = f
            .core
            .shared
            .store
            .load(state, vw_session::LoadKind::Resume)
            .unwrap();
        assert_plain(
            &crate::sessions::snapshot(&f.core.shared, "chat")
                .unwrap()
                .state["history"][0],
        );
        // Display projection must leave Vibe's stored refusal intact.
        assert_eq!(
            f.core.shared.store.view("chat").unwrap().state["history"][0],
            raw
        );
    }
    assert_eq!(f.core.asks(), []);
    f.finish().await;
}

#[test]
fn rulecopy_vibe_never_push_is_plain_in_added_and_updated_events() {
    let entry = push_receipt();
    let event = CoreEvent::from_delivery(vw_session::Delivery::Change(
        vw_session::Change::EntryUpserted {
            session_id: "chat".into(),
            entry: entry.clone(),
            replaced: false,
        },
    ))
    .unwrap();
    let CoreEvent::Change {
        change: SessionChange::EntryUpserted { entry: shown, .. },
        ..
    } = event
    else {
        panic!("entry event")
    };
    assert_plain(&shown);
    let event = CoreEvent::from_delivery(vw_session::Delivery::Change(
        vw_session::Change::EntryPatched {
            session_id: "chat".into(),
            entry_id: "push".into(),
            patch: vec![json!({"op":"replace", "path":"/state", "value":entry["state"]})],
            browser_entry: None,
            failed_tool_entry: None,
        },
    ))
    .unwrap();
    let CoreEvent::Change {
        change: SessionChange::EntryPatched { patch, .. },
        ..
    } = event
    else {
        panic!("patch event")
    };
    assert_plain(&json!({"state":patch[0]["value"]}));
}

#[tokio::test]
async fn rulecopy_wrapped_never_is_bound_to_the_own_tool_in_that_chat() {
    let f = crate::feature_test_core::Fixture::new().await;
    let reason = push_never();
    let mut own = push_receipt();
    let error = json!({"code":"mcp_tool_error", "message":reason});
    own["state"] = json!({
        "status":"failed", "decision":"execute", "approvalSource":"bypass", "approvalType":"always",
        "error":error, "outputText":reason, "display":{"message":reason,"success":false},
        "output":{"type":"failure","error":error,"content":[{"type":"text","text":reason}],
            "_meta":{"approval":{"decision":"execute","approvalSource":"bypass","approvalType":"always"}}},
    });
    let mut connector = own.clone();
    connector["sessionId"] = json!("other");
    connector["detail"]["toolName"] = json!("mcp_other.push");
    for (chat, entry) in [("chat", &own), ("other", &connector)] {
        let mut running = entry.clone();
        running["state"] = json!({"status":"running"});
        running["generationStatus"] = json!("running");
        let _ = f
            .core
            .shared
            .store
            .load(
                json!({"session":{"id":chat,"cwd":f.root},"history":[running],"turns":[]}),
                vw_session::LoadKind::New,
            )
            .unwrap();
    }
    let mut sub = f.core.subscribe(None);
    while sub.try_next().is_some() {}
    for (chat, entry) in [("chat", &own), ("other", &connector)] {
        let wire_patch: Vec<_> = if chat == "chat" {
            entry["state"].as_object().unwrap().iter().map(|(field, value)| {
                json!({"op":"add", "path":format!("/state/{field}"), "value":value})
            }).collect()
        } else {
            vec![json!({"op":"replace", "path":"/state", "value":entry["state"]})]
        };
        let _ = f.core.shared.store.apply(vw_session::Notification::new(
            "history/entryUpdated",
            json!({
                "sessionId":chat,"eventId":1,"entryId":"push", "patch":wire_patch,
            }),
        ));
        let patch = std::iter::from_fn(|| sub.try_next())
            .find_map(|event| match event {
                CoreEvent::Change {
                    change:
                        SessionChange::EntryPatched {
                            session_id, patch, ..
                        },
                    ..
                } if session_id == chat => Some(patch),
                _ => None,
            })
            .expect("live patch for this chat");
        let outgoing = patch.last().unwrap();
        assert_eq!(outgoing["path"], "/state");
        let projected = &outgoing["value"];
        let snapshot = crate::sessions::snapshot(&f.core.shared, chat).unwrap();
        assert_eq!(&snapshot.state["history"][0]["state"], projected);
        if chat == "chat" {
            assert_plain(&snapshot.state["history"][0]);
            assert_eq!(projected["output"]["_meta"]["approval"]["decision"], "skip");
        } else {
            assert_eq!(projected, &entry["state"]);
        }
        assert_eq!(
            f.core.shared.store.view(chat).unwrap().state["history"][0]["state"],
            entry["state"]
        );
    }
    let mut other_error = own.clone();
    other_error["state"]["error"]["message"] = json!("Not run: a different reason.");
    let mut result = json!({"items":[other_error, null, {"type":"effect","state":own["state"]}]});
    let before = result.clone();
    crate::sessions::project_result(
        &f.core.shared,
        "session/history/list",
        &json!({}),
        &mut result,
    );
    assert_eq!(result, before);
    f.finish().await;
}

#[tokio::test]
async fn rulecopy_two_chats_keep_distinct_rules_and_missing_fields_refuse() {
    let f = crate::feature_test_core::Fixture::new().await;
    let first = f.root.join("first");
    let second = f.root.join("second");
    std::fs::create_dir_all(first.join(".vibe")).unwrap();
    std::fs::write(
        first.join(".vibe/config.toml"),
        "[tools.write_file]\npermission='never'\n",
    )
    .unwrap();
    f.load("first", &first, &[], true);
    f.load("second", &second, &[], true);
    for mode in ["accept-edits", "auto-approve"] {
        for chat in ["first", "second"] {
            f.core.shared.access.observe_request(
                "session/agent/update",
                chat,
                &json!({"agentName":mode}),
            );
        }
        let blocked = json!({"session_id":"first", "tool_call_id":"same-call", "tool_name":"file_system.write_file"});
        let allowed = json!({"session_id":"second", "tool_call_id":"same-call", "tool_name":"file_system.write_file"});
        let (blocked, allowed) = tokio::join!(
            person_rule_in_hook(&f.core.shared, &blocked),
            person_rule_in_hook(&f.core.shared, &allowed),
        );
        assert_eq!(
            blocked,
            Err("Not run: your rule for write_file says Never.".into())
        );
        assert_eq!(allowed, Ok(()));
    }
    for field in ["session_id", "tool_call_id", "tool_name"] {
        for value in [Value::Null, json!("")] {
            let mut payload = json!({"session_id":"second", "tool_call_id":"call", "tool_name":"file_system.write_file"});
            payload[field] = value;
            assert_eq!(
                person_rule_in_hook(&f.core.shared, &payload).await,
                Err(format!("Not run: missing {field} in the tool check."))
            );
        }
    }
    assert_eq!(f.core.asks(), []);
    f.finish().await;
}

#[tokio::test]
async fn rulecopy_other_refusals_and_tool_arguments_keep_their_original_text() {
    let f = crate::feature_test_core::Fixture::new().await;
    let raw = push_receipt();
    for (pointer, replacement) in [
        ("/state/approvalSource", json!("user")),
        ("/state/approvalSource", json!("bypass")),
        ("/state/error/code", json!("mcp_transport_failed")),
        ("/state/error/message", json!("A different refusal")),
        ("/detail/toolName", json!("mcp_other.push")),
        ("/type", json!("message")),
    ] {
        let mut entry = raw.clone();
        *entry.pointer_mut(pointer).unwrap() = replacement;
        let mut result = json!({"state":{"history":[entry]}});
        let expected = result.clone();
        crate::sessions::project_result(&f.core.shared, "session/read", &json!({}), &mut result);
        assert_eq!(result, expected, "{pointer}");
    }
    for item in [
        Value::Null,
        json!({}),
        json!({"type":"effect"}),
        json!({"detail":{"toolName":"mcp_vw.push"}}),
    ] {
        let mut result = item.clone();
        crate::sessions::project_result(&f.core.shared, "session/read", &json!({}), &mut result);
        assert_eq!(result, item);
    }
    let mut entry = raw.clone();
    entry["detail"]["input"] = raw.clone();
    let mut result = json!({"items":[entry]});
    crate::sessions::project_result(
        &f.core.shared,
        "session/history/list",
        &json!({}),
        &mut result,
    );
    assert_plain(&result["items"][0]);
    assert_eq!(result["items"][0]["detail"]["input"], raw);
    let once = result.clone();
    crate::sessions::project_result(
        &f.core.shared,
        "session/history/list",
        &json!({}),
        &mut result,
    );
    assert_eq!(once, result);
    f.finish().await;
}

#[tokio::test]
async fn rulecopy_subscription_projects_live_refusals_and_replays_the_same_snapshot() {
    let f = crate::feature_test_core::Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    let mut sub = f.core.subscribe(Some("chat".into()));
    while sub.try_next().is_some() {}
    let raw = push_receipt();
    let added = f.core.shared.store.apply(vw_session::Notification::new(
        "history/entryAdded",
        json!({
            "sessionId":"chat", "eventId":1, "entry":raw,
        }),
    ));
    assert!(added.actions.is_empty(), "{added:?}");
    let mut saw_added = false;
    while let Some(event) = sub.try_next() {
        if let CoreEvent::Change {
            change: SessionChange::EntryUpserted { entry, .. },
            ..
        } = event
        {
            assert_plain(&entry);
            saw_added = true;
        }
    }
    assert!(saw_added);
    let updated = f.core.shared.store.apply(vw_session::Notification::new(
        "history/entryUpdated",
        json!({
            "sessionId":"chat", "eventId":2, "entryId":"push",
            "patch":[{"op":"replace", "path":"/state", "value":raw["state"]}],
        }),
    ));
    assert!(updated.actions.is_empty(), "{updated:?}");
    let mut saw_updated = false;
    while let Some(event) = sub.try_next() {
        if let CoreEvent::Change {
            change: SessionChange::EntryPatched { patch, .. },
            ..
        } = event
        {
            assert_plain(&json!({"state":patch[0]["value"]}));
            saw_updated = true;
        }
    }
    assert!(saw_updated);
    let mut reopened = f.core.subscribe(Some("chat".into()));
    let mut saw_snapshot = false;
    while let Some(event) = reopened.try_next() {
        if let CoreEvent::Snapshot { snapshot } = event {
            assert_plain(&snapshot.state["history"][0]);
            saw_snapshot = true;
        }
    }
    assert!(saw_snapshot);
    assert_eq!(
        f.core.shared.store.view("chat").unwrap().state["history"][0],
        raw
    );
    assert_eq!(f.core.asks(), []);
    f.finish().await;
}

#[tokio::test]
async fn every_own_tool_never_reply_uses_the_plain_sentence_in_both_modes() {
    let f = crate::feature_test_core::Fixture::new().await;
    let mut all_failures = Vec::new();
    for mode in ["accept-edits", "auto-approve"] {
        f.core.shared.access.observe_request(
            "session/agent/update",
            "chat",
            &json!({"agentName":mode}),
        );
        let mut failures = Vec::new();
        for tool in vw_agent_tools::wire::tools::SESSION_TOOLS {
            let mut raw = push_receipt();
            let upstream = format!("Tool 'vw_{tool}' is permanently disabled");
            raw["detail"]["toolName"] = json!(format!("mcp_vw.{tool}"));
            for pointer in [
                "/state/error/message",
                "/state/output/error/message",
                "/state/display/message",
            ] {
                *raw.pointer_mut(pointer).unwrap() = json!(upstream);
            }
            let plain = vw_vocabulary::own_tool(tool).expect("plain own tool name");
            let expected = format!("Not run: your rule for \"{plain}\" says Never.");
            let mut result = json!({"state":{"history":[raw]}});
            crate::sessions::project_result(
                &f.core.shared,
                "session/read",
                &json!({"sessionId":"chat"}),
                &mut result,
            );
            let state = &result["state"]["history"][0]["state"];
            if state["error"]["message"] != expected
                || state["outputText"] != expected
                || state["display"]["message"] != expected
                || state["output"]["error"]["message"] != expected
            {
                failures.push(tool);
            }
            assert_eq!(state["status"], "failed");
            assert_eq!(state["decision"], "skip");
        }
        if !failures.is_empty() {
            all_failures.push(format!("{mode}: {failures:?}"));
        }
    }
    f.finish().await;
    assert!(all_failures.is_empty(), "{}", all_failures.join("\n"));
}

#[tokio::test]
async fn person_context_prefers_subchat_view_agent_over_parent_runtime() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    f.load("owner", &f.root.join("owner"), &[], false);
    let _ = shared.store.apply(vw_session::Notification::new(
        "runtime/updated",
        json!({"sessionId":"owner", "runtime":{"activeAgent":{"name":"auto-approve"}}}),
    ));
    let _ = shared
        .store
        .load(
            json!({
                "session":{"id":"child","parentSessionId":"owner","cwd":f.root.join("child"),"agent":{"name":"accept-edits"}},
                "history":[],"turns":[]
            }),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let _ = shared
        .store
        .load(
            json!({
                "session":{"id":"child-fallback","parentSessionId":"owner","cwd":f.root.join("child-fallback")},
                "history":[],"turns":[]
            }),
            vw_session::LoadKind::New,
        )
        .unwrap();
    assert_eq!(
        person_context(shared, "owner", "child").agent.as_deref(),
        Some("accept-edits")
    );
    assert_eq!(
        person_context(shared, "owner", "child-fallback")
            .agent
            .as_deref(),
        Some("auto-approve")
    );
    f.finish().await;
}

#[tokio::test]
async fn hook_routes_reject_malformed_non_null_parent_session_id() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    f.load("owner", &f.root.join("owner"), &[], true);
    let _ = shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("owner")
        .unwrap();
    for bad in [json!(""), json!(123), json!("a".repeat(257))] {
        let rule_err = person_rule_in_hook(
            shared,
            &json!({
                "session_id":"owner",
                "parent_session_id":bad,
                "tool_call_id":"call-policy",
                "tool_name":"file_system.bash",
                "tool_input":{"command":"echo hi"}
            }),
        )
        .await;
        assert!(rule_err.is_err(), "person_rule_in_hook accepted {bad}");
        let receipt_err = super::super::receipts::issue(
            shared,
            &json!({
                "session_id":"owner",
                "parent_session_id":bad,
                "tool_call_id":"call-receipt",
                "tool_name":"mcp_vw.search",
                "tool_input":{"query":"hi"}
            }),
        )
        .await;
        assert!(receipt_err.is_err(), "receipts::issue accepted {bad}");
    }
    f.finish().await;
}
