//! Connected-browser write packages and helper capability mismatches.
//! Uses authenticated helper-shaped answers and the real browser card/receipt path.
use super::{
    output_tests,
    read_consent_tests::{core, wait_for_card},
    test_support,
};
use crate::{Origin, ask::tool_calls};
use serde_json::json;

#[tokio::test]
async fn a_known_write_batch_asks_once_before_any_step() {
    let core = core("browser-batch-package").await;
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            output_tests::status(args)
        } else {
            output_tests::mcp(json!({"status":"completed","data":{"action":args["action"]}}))
        }
    });
    let shared = core.shared.clone();
    let task = tokio::spawn(async move {
        crate::agent_tools::prepare(
            &shared,
            "s",
            "s",
            "batch-write",
            "chrome_execute",
            &mut json!({"sessionId":"t","steps":[
                {"action":"page.type","args":{"text":"example"}},
                {"action":"page.commit","args":{}},
                {"action":"files.upload","args":{"paths":["example.txt"]}}
            ]}),
        )
        .await
    });
    let id = wait_for_card(&core.shared, &task).await;
    assert!(seen.lock().unwrap().is_empty());
    tool_calls::answer_by(
        &core.shared,
        Origin::Ui,
        "s",
        &id,
        &json!({"decision":{"type":"approve"}}),
        vw_ask::AnsweredBy::Person,
    )
    .unwrap();
    let answer = task.await.unwrap().unwrap().unwrap().await.unwrap();
    assert_eq!(
        answer["vwMcpResult"]["structuredContent"]["status"],
        "completed"
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(tool, _)| tool == "chrome_execute")
            .count(),
        3
    );
    assert_eq!(core.shared.asks.list(), [] as [vw_ask::Ask; 0]);
    core.shutdown().await;
}

#[tokio::test]
async fn a_legacy_capability_failure_asks_without_guessing_that_input_can_be_replayed() {
    let core = core("browser-legacy-send").await;
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            output_tests::status(args)
        } else {
            output_tests::mcp(
                json!({"status":"failed","operationId":"old","error":{"code":"CAPABILITY_REQUIRED"}}),
            )
        }
    });
    let shared = core.shared.clone();
    let task = tokio::spawn(async move {
        crate::agent_tools::prepare(
            &shared,
            "s",
            "s",
            "legacy",
            "chrome_execute",
            &mut json!({"sessionId":"t","action":"page.click","args":{"ref":"button"}}),
        )
        .await
    });
    let id = wait_for_card(&core.shared, &task).await;
    tool_calls::answer_by(
        &core.shared,
        Origin::Ui,
        "s",
        &id,
        &json!({"decision":{"type":"approve"}}),
        vw_ask::AnsweredBy::Person,
    )
    .unwrap();
    let answer = task.await.unwrap().unwrap().unwrap().await.unwrap();
    assert_eq!(
        answer["vwMcpResult"]["structuredContent"]["status"],
        "failed"
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(tool, _)| tool == "chrome_execute")
            .count(),
        1
    );
    core.shutdown().await;
}

#[tokio::test]
async fn form_sends_use_the_chat_mode_without_a_send_card() {
    for mode in ["accept-edits", "auto-approve"] {
        let core = core(&format!("browser-form-send-free-{mode}")).await;
        core.shared
            .access
            .observe_request("session/agent/update", "s", &json!({"agentName":mode}));
        let seen = test_support::answering(&core.shared, |tool, args| {
            if tool == "chrome_status" {
                output_tests::status(args)
            } else {
                output_tests::mcp(json!({"status":"completed","data":{"action":args["action"]}}))
            }
        });
        for (index, args) in [
            json!({"action":"page.click","args":{"ref":"button"}}),
            json!({"action":"page.key","args":{"key":"Enter"}}),
            json!({"action":"page.commit","args":{"ref":"button"}}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut request = args.clone();
            request["sessionId"] = json!("t");
            let prepared = crate::agent_tools::prepare(
                &core.shared,
                "s",
                "s",
                &format!("send-{index}"),
                "chrome_execute",
                &mut request,
            )
            .await
            .unwrap();
            let result = if let Some(execute) = prepared {
                execute.await.unwrap()
            } else {
                super::gateway::call(&core.shared, "s", "chrome_execute", request)
                    .await
                    .unwrap()
            };
            assert_eq!(
                result["vwMcpResult"]["structuredContent"]["status"],
                "completed"
            );
            assert!(core.shared.asks.list().is_empty(), "{mode}: {args}");
        }
        {
            let calls = seen.lock().unwrap();
            let sent: Vec<_> = calls
                .iter()
                .filter(|(tool, _)| tool == "chrome_execute")
                .collect();
            assert_eq!(sent.len(), 3, "{mode}: {calls:?}");
            for ((_, request), action) in
                sent.into_iter()
                    .zip(["page.click", "page.key", "page.commit"])
            {
                assert_eq!(request["action"], action, "{mode}: {request}");
                let capabilities = request["_approvedCapabilities"].as_array().unwrap();
                assert!(
                    capabilities.contains(&json!("page.commit")),
                    "{mode}: {request}"
                );
                if mode == "accept-edits" {
                    assert!(!capabilities.contains(&json!("raw.execute")), "{request}");
                }
            }
        }
        core.shutdown().await;
    }
}

#[tokio::test]
async fn helper_page_commit_capability_failure_is_final_without_a_second_card() {
    for mode in ["accept-edits", "auto-approve"] {
        let core = core(&format!("browser-send-capability-{mode}")).await;
        core.shared
            .access
            .observe_request("session/agent/update", "s", &json!({"agentName":mode}));
        let seen = test_support::answering(&core.shared, |tool, args| {
            if tool == "chrome_status" {
                output_tests::status(args)
            } else {
                output_tests::mcp(json!({"status":"failed","operationId":"old","error":{
                    "code":"CAPABILITY_REQUIRED","details":{"capability":"page.commit","noEffect":true}
                }}))
            }
        });
        let mut request = json!({"sessionId":"t","action":"page.click","args":{"ref":"button"}});
        let prepared = crate::agent_tools::prepare(
            &core.shared,
            "s",
            "s",
            "send-capability",
            "chrome_execute",
            &mut request,
        )
        .await
        .unwrap();
        let result = if let Some(execute) = prepared {
            execute.await.unwrap()
        } else {
            super::gateway::call(&core.shared, "s", "chrome_execute", request)
                .await
                .unwrap()
        };
        assert_eq!(
            result["vwMcpResult"]["structuredContent"]["status"],
            "failed"
        );
        assert!(core.shared.asks.list().is_empty(), "{mode}");
        {
            let calls = seen.lock().unwrap();
            assert_eq!(
                calls
                    .iter()
                    .filter(|(tool, _)| tool == "chrome_execute")
                    .count(),
                1,
                "{mode}: {calls:?}"
            );
        }
        core.shutdown().await;
    }
}
