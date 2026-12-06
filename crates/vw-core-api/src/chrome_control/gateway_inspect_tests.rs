//! Mixed-tab inspection through the checked gateway and a helper that rejects a closed target.
use super::super::{gateway, output_tests, test_support};
use serde_json::json;

#[tokio::test]
async fn mixed_inspect_keeps_available_tab_and_names_unavailable_tab() {
    let core = output_tests::core("inspect-mixed-tabs").await;
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            return output_tests::status(args);
        }
        output_tests::mcp(
            json!({"operationId":"mixed","status":"completed","action":"tabs.inspect_other",
            "data":{"tabs":[{"tabId":11,"title":"Open tab"}]},
            "refusedTabs":[{"tabId":22,"code":"TARGET_CLOSED","message":"tab closed"}]}),
        )
    });
    let answer = gateway::call(
        &core.shared,
        "s",
        "chrome_execute",
        json!({"sessionId":"t", "action":"tabs.inspect_other", "args":{"tabIds":[11,22]}}),
    )
    .await
    .unwrap();
    let body = &answer["vwMcpResult"]["structuredContent"];
    assert_eq!(body["results"].as_array().map(Vec::len), Some(2), "{body}");
    assert_eq!(body["results"][0]["tabId"], 11);
    assert_eq!(body["results"][0]["result"]["status"], "completed");
    assert_eq!(body["results"][1]["tabId"], 22);
    assert_eq!(body["results"][1]["result"]["status"], "failed");
    assert!(
        body["results"][1]["result"]
            .to_string()
            .contains("TARGET_CLOSED")
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(tool, _)| tool == "chrome_execute")
            .count(),
        1,
        "one helper request for both tabs"
    );
    core.shutdown().await;
}

#[tokio::test]
async fn mixed_inspect_preserves_read_modes_and_another_chats_lease() {
    let core = output_tests::core("inspect-modes-and-other-chat").await;
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            return output_tests::status(args);
        }
        output_tests::mcp(json!({"status":"completed","action":"tabs.inspect_other",
            "data":{"tabs":[{"tabId":11}]},
            "refusedTabs":[{"tabId":22,"code":"TARGET_CLOSED","message":"closed"}]}))
    });
    for mode in ["ask", "accept-edits", "auto-approve"] {
        core.shared.access.observe_request(
            "session/approvalPolicy/update",
            "s",
            &json!({"approvalPolicy":mode}),
        );
        let answer = gateway::call(
            &core.shared,
            "s",
            "chrome_execute",
            json!({"sessionId":"t","action":"tabs.inspect_other","args":{"tabIds":[22,11]}}),
        )
        .await
        .unwrap();
        let rows = &answer["vwMcpResult"]["structuredContent"]["results"];
        assert_eq!(rows[0]["result"]["status"], "failed", "{mode}: {answer}");
        assert_eq!(rows[1]["result"]["status"], "completed", "{mode}: {answer}");
    }
    test_support::chat(&core.shared, "another-chat");
    let before = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(tool, _)| tool == "chrome_execute")
        .count();
    let other = gateway::call(
        &core.shared,
        "another-chat",
        "chrome_execute",
        json!({"sessionId":"t","action":"tabs.inspect_other","args":{"tabIds":[11,22]}}),
    )
    .await;
    if let Ok(answer) = other {
        assert_ne!(
            answer["vwMcpResult"]["structuredContent"]["status"], "completed",
            "{answer}"
        );
    }
    let after = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(tool, _)| tool == "chrome_execute")
        .count();
    assert_eq!(
        before, after,
        "another chat must never dispatch on this lease"
    );
    core.shutdown().await;
}

/// Inspects tabs 22 and 11 in one call that the helper answers with `failure`; the whole answer and how many helper
/// requests were made.
async fn inspect_with(name: &str, failure: serde_json::Value) -> (serde_json::Value, usize) {
    let core = output_tests::core(name).await;
    let seen = test_support::answering(&core.shared, move |tool, args| {
        if tool == "chrome_status" {
            return output_tests::status(args);
        }
        // A call that includes tab 22 fails as a whole with `failure`; the answer for each tab of that call is that failure.
        if args["args"]["tabIds"]
            .as_array()
            .unwrap()
            .contains(&json!(22))
        {
            output_tests::mcp(failure.clone())
        } else {
            output_tests::mcp(
                json!({"status":"completed","action":"tabs.inspect_other","data":{"tabs":[{"tabId":11}]}}),
            )
        }
    });
    let answer = gateway::call(
        &core.shared,
        "s",
        "chrome_execute",
        json!({"sessionId":"t","action":"tabs.inspect_other","args":{"tabIds":[22,11]}}),
    )
    .await
    .unwrap();
    let asked = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(tool, _)| tool == "chrome_execute")
        .count();
    core.shutdown().await;
    (answer["vwMcpResult"]["structuredContent"].clone(), asked)
}

/// The helper's own failure marker for a call that never reached a tab (a broker fault).
fn broker_fault(code: &str, message: &str) -> serde_json::Value {
    let error = json!({"code":code,"message":message});
    json!({"error":error,"hostError":error})
}

#[tokio::test]
async fn a_busy_tab_has_its_own_kind_and_words_for_the_agent() {
    for (name, code) in [
        ("inspect-busy-tab", "TAB_BUSY"),
        ("inspect-busy-op", "OPERATION_BUSY"),
        ("inspect-busy-queue", "BUSY"),
    ] {
        let (body, asked) =
            inspect_with(name, broker_fault(code, "Another chat has work on it")).await;
        assert_eq!(
            body["results"][0]["result"]["reason"], "BUSY",
            "{code}: {body}"
        );
        // The helper's one failed answer is each tab's answer.
        assert_eq!(
            body["results"][1]["result"]["reason"], "BUSY",
            "{code}: {body}"
        );
        assert_eq!(asked, 1, "one helper request answers both tabs");
        assert_eq!(
            body["reasonDescriptions"]["BUSY"],
            "The tab is busy. Try again when the current action has finished."
        );
    }
}

#[tokio::test]
async fn a_chat_whose_browser_work_was_not_running_is_not_a_paused_tab() {
    let (body, _) = inspect_with(
        "inspect-not-running",
        broker_fault(
            "CONTROL_SUSPENDED",
            "Session start must be acknowledged before use",
        ),
    )
    .await;
    assert_eq!(
        body["results"][0]["result"]["reason"], "NOT_RUNNING",
        "{body}"
    );
    assert_eq!(
        body["reasonDescriptions"]["NOT_RUNNING"],
        vw_vocabulary::texts::BROWSER_NOT_RUNNING_CALL
    );
    // A tab the person paused stays paused.
    let (body, _) = inspect_with(
        "inspect-person-paused",
        broker_fault("PERSON_PAUSED", "paused"),
    )
    .await;
    assert_eq!(body["results"][0]["result"]["reason"], "PAUSED", "{body}");
}

#[tokio::test]
async fn a_code_only_the_page_envelope_holds_never_chooses_the_kind() {
    // An adapter-shaped failure: its error is not the broker's marker and its code is not in the core's closed list,
    // so the code stays inside `untrustedPageContent`, where a page may have written it.
    for (name, code) in [
        ("inspect-envelope-paused", "PERSON_PAUSED"),
        ("inspect-envelope-busy", "TAB_BUSY"),
        ("inspect-envelope-disconnected", "ADAPTER_DISCONNECTED"),
    ] {
        let failure = json!({"status":"failed","action":"tabs.inspect_other","error":{"code":code,"message":"PAGE WORDS"}});
        let (body, asked) = inspect_with(name, failure).await;
        let row = &body["results"][0]["result"];
        assert_eq!(row["reason"], "UNAVAILABLE", "{code}: {body}");
        assert_eq!(row["untrustedPageContent"]["error"]["code"], code, "{body}");
        assert_eq!(asked, 1, "{code}: one helper request answers both tabs");
    }
    // A code of the closed list the core maps itself is typed by the core, wherever the helper put it.
    let closed = json!({"status":"failed","action":"tabs.inspect_other","error":{"code":"window_closed","message":"gone"}});
    let (body, _) = inspect_with("inspect-envelope-closed", closed).await;
    assert_eq!(
        body["results"][0]["result"]["reason"], "TARGET_CLOSED",
        "{body}"
    );
}

#[tokio::test]
async fn adapter_diagnostic_cannot_change_an_explicit_receipt_status_or_count() {
    for (status, expected_total, expected_overall) in
        [("unknown", 2, "partial"), ("completed", 0, "completed")]
    {
        for code in ["window_closed", "UNMAPPED"] {
            let failure = json!({"status":status,"action":"tabs.inspect_other","error":{"code":code,"message":"diagnostic"}});
            let (body, asked) =
                inspect_with(&format!("inspect-status-{status}-{code}"), failure).await;
            let rows = body["results"].as_array().unwrap();
            assert_eq!(rows[0]["result"]["status"], status, "{body}");
            assert_eq!(body["status"], expected_overall, "{body}");
            assert_eq!(
                rows.iter()
                    .filter(|row| row["result"]["status"] != "completed")
                    .count(),
                expected_total,
                "{body}"
            );
            if status == "unknown" {
                assert_eq!(rows[0]["result"]["reason"], "UNKNOWN", "{body}");
            }
            assert_eq!(asked, 1);
        }
    }
}

#[tokio::test]
async fn absent_receipt_status_is_failed_for_mapped_and_unmapped_diagnostics() {
    for code in ["window_closed", "UNMAPPED"] {
        let failure =
            json!({"action":"tabs.inspect_other","error":{"code":code,"message":"diagnostic"}});
        let (body, asked) = inspect_with(&format!("inspect-no-status-{code}"), failure).await;
        assert_eq!(body["results"][0]["result"]["status"], "failed", "{body}");
        assert_eq!(body["status"], "partial", "{body}");
        assert_eq!(asked, 1);
    }
}

#[tokio::test]
async fn broker_failure_still_overrides_an_inconsistent_completed_receipt() {
    let mut failure = broker_fault("BUSY", "busy");
    failure["status"] = json!("completed");
    failure["action"] = json!("tabs.inspect_other");
    let (body, asked) = inspect_with("inspect-broker-inconsistent", failure).await;
    assert_eq!(body["results"][0]["result"]["status"], "failed", "{body}");
    assert_eq!(body["results"][0]["result"]["reason"], "BUSY", "{body}");
    assert_eq!(body["status"], "partial", "{body}");
    assert_eq!(asked, 1);
}

#[tokio::test]
async fn broker_and_adapter_status_survive_observation_budgeting() {
    for size in [20, 20_000] {
        for broker in [true, false] {
            let error = json!({"code":"BUSY","message":"busy"});
            let mut answer = json!({"status":"completed","action":"tabs.inspect_other", "error":error,
                "data":{"readId":"observation", "text":"ordinary page words ".repeat(size)}});
            if broker {
                answer["hostError"] = error;
            }
            let (body, asked) = inspect_with(&format!("budget-{size}-{broker}"), answer).await;
            let expected = if broker { "failed" } else { "completed" };
            assert_eq!(
                body["results"][0]["result"]["status"], expected,
                "size={size} broker={broker}"
            );
            assert_eq!(body["status"], if broker { "partial" } else { "completed" });
            assert_eq!(asked, 1);
        }
    }
}

#[tokio::test]
async fn a_receipt_that_says_unknown_is_unknown_whatever_its_code() {
    let failure = json!({"status":"unknown","action":"tabs.inspect_other","error":{"code":"WHATEVER","message":"x"}});
    let (body, _) = inspect_with("inspect-unknown-receipt", failure).await;
    assert_eq!(body["results"][0]["result"]["reason"], "UNKNOWN", "{body}");
}

/// A helper that answers a grouped inspection whole: records for the readable tabs (ids under 20), its own refusals for
/// 22 (closed), 33 (unsupported) and 55 (busy), and browser-side failures inside the data for 44 (busy-looking code, which
/// the core must not trust) and 45 (a closed tab).
fn grouped_answer(ids: &[serde_json::Value]) -> serde_json::Value {
    let id_of = |id: &serde_json::Value| id.as_u64().unwrap_or_default();
    let tabs: Vec<_> = ids
        .iter()
        .filter(|id| id_of(id) < 20)
        .map(|id| json!({"tabId":id,"title":format!("Tab {id}")}))
        .collect();
    let refused: Vec<_> = ids
        .iter()
        .filter(|id| matches!(id_of(id), 22 | 33 | 55) || id_of(id) >= 100)
        .map(|id| {
            let code = match id_of(id) {
                22 => "TARGET_CLOSED",
                55 => "TAB_BUSY",
                _ => "UNSUPPORTED_TARGET",
            };
            json!({"tabId":id,"code":code,"message":"The helper's words for this tab."})
        })
        .collect();
    let unavailable: Vec<_> = ids
        .iter()
        .filter(|id| matches!(id_of(id), 44 | 45))
        .map(|id| {
            let code = if id_of(id) == 44 {
                "TAB_BUSY"
            } else {
                "TARGET_CLOSED"
            };
            json!({"tabId":id,"code":code,"message":"The browser's words for this tab."})
        })
        .collect();
    let mut data = json!({"tabs":tabs});
    if !unavailable.is_empty() {
        data["unavailable"] = json!(unavailable);
    }
    let mut answer = json!({"operationId":"grouped","status":"completed","action":"tabs.inspect_other","data":data});
    if !refused.is_empty() {
        answer["refusedTabs"] = json!(refused);
    }
    answer
}

async fn inspect_grouped(name: &str, ids: serde_json::Value) -> (serde_json::Value, usize) {
    let core = output_tests::core(name).await;
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            return output_tests::status(args);
        }
        let ids = args["args"]["tabIds"].as_array().unwrap();
        output_tests::mcp(grouped_answer(ids))
    });
    let answer = gateway::call(
        &core.shared,
        "s",
        "chrome_execute",
        json!({"sessionId":"t","action":"tabs.inspect_other","args":{"tabIds":ids}}),
    )
    .await
    .unwrap();
    let asked = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(tool, _)| tool == "chrome_execute")
        .count();
    core.shutdown().await;
    (answer["vwMcpResult"]["structuredContent"].clone(), asked)
}

#[tokio::test]
async fn several_tabs_are_asked_in_one_helper_request_and_each_keeps_its_own_answer() {
    let (body, asked) =
        inspect_grouped("inspect-one-request", json!([11, 22, 33, 12, 44, 45, 55])).await;
    assert_eq!(asked, 1, "{body}");
    let rows = body["results"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["tabId"].clone())
            .collect::<Vec<_>>(),
        vec![
            json!(11),
            json!(22),
            json!(33),
            json!(12),
            json!(44),
            json!(45),
            json!(55)
        ]
    );
    assert_eq!(rows[0]["result"]["status"], "completed", "{body}");
    assert_eq!(
        rows[0]["result"]["untrustedPageContent"]["data"]["tabs"][0]["title"], "Tab 11",
        "{body}"
    );
    assert_eq!(
        rows[0]["result"]["untrustedPageContent"]["data"]["tabs"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "{body}"
    );
    assert_eq!(
        rows[3]["result"]["untrustedPageContent"]["data"]["tabs"][0]["title"], "Tab 12",
        "{body}"
    );
    let reason = |index: usize| {
        (
            rows[index]["result"]["status"].clone(),
            rows[index]["result"]["reason"].clone(),
        )
    };
    // The helper's own refusals choose their kind; a failure inside the browser's data is typed only by the closed list.
    assert_eq!(
        reason(1),
        (json!("failed"), json!("TARGET_CLOSED")),
        "{body}"
    );
    assert_eq!(reason(2), (json!("failed"), json!("UNAVAILABLE")), "{body}");
    assert_eq!(
        reason(4),
        (json!("failed"), json!("UNAVAILABLE")),
        "a busy-looking code inside the data is not trusted: {body}"
    );
    assert_eq!(
        reason(5),
        (json!("failed"), json!("TARGET_CLOSED")),
        "{body}"
    );
    assert_eq!(reason(6), (json!("failed"), json!("BUSY")), "{body}");
    assert_eq!(body["status"], "partial", "{body}");
    assert_eq!(
        body["reasonDescriptions"]["TARGET_CLOSED"],
        "The tab was closed."
    );
}

#[tokio::test]
async fn forty_tabs_take_two_helper_requests_in_the_order_asked() {
    let ids: Vec<_> = (100..140).map(|id| json!(id)).collect();
    let (body, asked) = inspect_grouped("inspect-forty", json!(ids)).await;
    assert_eq!(asked, 2, "{body}");
    let rows = body["results"].as_array().unwrap();
    assert_eq!(rows.len(), 40, "{body}");
    assert_eq!(rows[0]["tabId"], 100);
    assert_eq!(rows[39]["tabId"], 139);
}

#[tokio::test]
async fn an_answer_that_lists_tabs_but_leaves_one_out_fails_that_tab_alone() {
    let core = output_tests::core("inspect-leaves-out").await;
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            return output_tests::status(args);
        }
        let ids = args["args"]["tabIds"].as_array().unwrap();
        let shown: Vec<_> = ids.iter().take(1).cloned().collect();
        output_tests::mcp(grouped_answer(&shown))
    });
    let answer = gateway::call(
        &core.shared,
        "s",
        "chrome_execute",
        json!({"sessionId":"t","action":"tabs.inspect_other","args":{"tabIds":[11,12]}}),
    )
    .await
    .unwrap();
    let body = &answer["vwMcpResult"]["structuredContent"];
    assert_eq!(body["status"], "partial", "{body}");
    assert_eq!(
        body["results"][0]["result"]["status"], "completed",
        "{body}"
    );
    assert_eq!(body["results"][1]["result"]["status"], "failed", "{body}");
    assert_eq!(
        body["results"][1]["result"]["reason"], "UNAVAILABLE",
        "{body}"
    );
    let asked = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(tool, _)| tool == "chrome_execute")
        .count();
    assert_eq!(asked, 1, "the missing tab is not asked about again");
    core.shutdown().await;
}
