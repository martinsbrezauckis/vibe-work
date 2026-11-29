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
        let ids = args["args"]["tabIds"].as_array().unwrap();
        if ids.contains(&json!(22)) {
            output_tests::mcp(
                json!({"operationId":"closed","status":"failed", "action":"tabs.inspect_other", "error":{"code":"TARGET_CLOSED","message":"tab closed"}}),
            )
        } else {
            output_tests::mcp(
                json!({"operationId":"open","status":"completed", "action":"tabs.inspect_other", "data":{"tabs":[{"tabId":11,"title":"Open tab"}]}}),
            )
        }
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
        2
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
        let id = args["args"]["tabIds"][0].clone();
        if id == 22 {
            output_tests::mcp(
                json!({"status":"failed","action":"tabs.inspect_other","error":{"code":"TARGET_CLOSED","message":"closed"}}),
            )
        } else {
            output_tests::mcp(
                json!({"status":"completed","action":"tabs.inspect_other","data":{"tabs":[{"tabId":id}]}}),
            )
        }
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
