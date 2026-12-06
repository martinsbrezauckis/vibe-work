//! Browser writes use tiered tool consent; ordinary reads run and secret reads require Full access.
use super::{output_tests, test_support};
use crate::{Origin, ask::tool_calls};
use serde_json::{Value, json};

pub(super) async fn core(name: &str) -> crate::Core {
    let core = crate::offline_core::start_with(name, |config, dir| {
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
        &json!({"approvalPolicy":"accept-edits"}),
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
    core
}

async fn prepare(
    shared: std::sync::Arc<crate::core::Shared>,
    args: Value,
) -> Result<Option<tool_calls::receipts::Execution>, String> {
    crate::agent_tools::prepare(
        &shared,
        "s",
        "s",
        "call",
        "chrome_execute",
        &mut args.clone(),
    )
    .await
}

#[tokio::test]
async fn personal_browser_reads_run_without_cards() {
    let core = core("browser-personal-reads").await;
    for action in [
        "history.read",
        "bookmarks.read",
        "cookies.metadata",
        "storage.metadata",
    ] {
        let args = json!({"sessionId":"t","action":action,"args":{}});
        assert!(super::check::authorize(&core.shared, "s", "chrome_execute", &args).is_ok());
        assert!(prepare(core.shared.clone(), args).await.unwrap().is_none());
        assert_eq!(core.shared.asks.list(), [] as [vw_ask::Ask; 0]);
    }
    core.shutdown().await;
}

#[tokio::test]
async fn discovery_names_retained_cards_and_keeps_reads_available_in_accept_edits() {
    let core = core("browser-read-discovery").await;
    let mut status = json!({"structuredContent":{"capabilities":{"actions":[{"action":"history.read"},{"action":"bookmarks.read"},{"action":"page.type"},{"action":"page.commit"},{"action":"raw.execute"},{"action":"tabs.close_user"}]}}});
    super::check::annotate_modes(
        &core.shared,
        "s",
        "chrome_status",
        &serde_json::Value::Null,
        &mut status,
    );
    let rows = status["structuredContent"]["capabilities"]["actions"]
        .as_array()
        .unwrap();
    for row in rows {
        let asks = false;
        let secret = row["action"] == "raw.execute";
        assert_eq!(row["approvalRequired"] == true, asks, "{row}");
        assert_eq!(row["allowedInThisMode"] == true, !secret, "{row}");
        assert_eq!(row.get("needs").is_some(), secret, "{row}");
    }
    core.shutdown().await;
}

#[tokio::test]
async fn browser_uploads_wait_for_once_session_or_no_before_any_helper_effect() {
    for action in ["files.upload"] {
        for decision in ["approve", "approve_for_session", "deny"] {
            let core = core(&format!("browser-write-{action}-{decision}")).await;
            let seen = test_support::answering(&core.shared, |tool, args| {
                if tool == "chrome_status" {
                    output_tests::status(args)
                } else {
                    output_tests::mcp(
                        json!({"status":"completed","action":args["action"],"data":{"changed":true}}),
                    )
                }
            });
            let args = json!({"sessionId":"t","action":action,"args":{"paths":["first.txt"]}});
            let task = tokio::spawn(prepare(core.shared.clone(), args.clone()));
            let id = wait_for_card(&core.shared, &task).await;
            assert!(seen.lock().unwrap().is_empty());
            let ask = core.shared.asks.get(&format!("callback:{id}")).unwrap();
            assert_eq!(
                ask.offers,
                vec![
                    vw_ask::Choice::Once,
                    vw_ask::Choice::Session,
                    vw_ask::Choice::No
                ]
            );
            tool_calls::answer_by_async(
                &core.shared,
                Origin::Ui,
                "s",
                &id,
                &json!({"decision":{"type":decision}}),
                vw_ask::AnsweredBy::Person,
            )
            .await
            .unwrap();
            let result = task.await.unwrap();
            if decision == "deny" {
                assert_eq!(result.err().unwrap(), vw_ask::DECLINED);
                assert!(seen.lock().unwrap().is_empty());
            } else {
                result.unwrap().unwrap().await.unwrap();
                let calls = seen.lock().unwrap().clone();
                let call = &calls
                    .iter()
                    .find(|(tool, _)| tool == "chrome_execute")
                    .unwrap()
                    .1;
                let caps = call["_approvedCapabilities"].as_array().unwrap();
                assert!(caps.contains(&json!("page.edit")));
                assert!(!caps.contains(&json!("page.commit")), "{action} {decision}");
                assert!(!caps.contains(&json!("raw.execute")));
                drop(calls);
                if decision == "approve_for_session" {
                    let changed = json!({"sessionId":"t","action":"files.upload","args":{"paths":["different.txt"]}});
                    assert!(
                        tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            prepare(core.shared.clone(), changed)
                        )
                        .await
                        .unwrap()
                        .unwrap()
                        .is_some()
                    );
                }
            }
            core.shutdown().await;
        }
    }
}

#[tokio::test]
async fn accept_edits_upload_waits_for_existing_choices_before_helper_effect() {
    let core = core("browser-accept-edits-retained-cards").await;
    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"accept-edits"}),
    );
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            output_tests::status(args)
        } else {
            panic!("unapproved browser effect: {tool}")
        }
    });
    assert!(
        prepare(
            core.shared.clone(),
            json!({"sessionId":"t","action":"page.type","args":{"ref":"field","text":"hello"}})
        )
        .await
        .unwrap()
        .is_some()
    );
    assert_eq!(core.shared.asks.list(), [] as [vw_ask::Ask; 0]);
    for action in ["files.upload"] {
        let input = if action == "files.upload" {
            json!({"paths":["checked.txt"]})
        } else {
            json!({})
        };
        let args = json!({"sessionId":"t","action":action,"args":input});
        let task = tokio::spawn(prepare(core.shared.clone(), args));
        let id = wait_for_card(&core.shared, &task).await;
        let ask = core.shared.asks.get(&format!("callback:{id}")).unwrap();
        assert_eq!(
            ask.offers,
            vec![
                vw_ask::Choice::Once,
                vw_ask::Choice::Session,
                vw_ask::Choice::No
            ]
        );
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|(tool, _)| tool != "chrome_execute")
        );
        tool_calls::answer_by(
            &core.shared,
            Origin::Ui,
            "s",
            &id,
            &json!({"decision":{"type":"deny"}}),
            vw_ask::AnsweredBy::Person,
        )
        .unwrap();
        assert_eq!(task.await.unwrap().err().as_deref(), Some(vw_ask::DECLINED));
    }
    core.shutdown().await;
}

#[tokio::test]
async fn write_consent_follows_fallback_mode_for_approved_call_but_not_direct_call() {
    let core = core("browser-write-mode-change").await;
    let seen = test_support::answering(&core.shared, |tool, args| {
        if tool == "chrome_status" {
            output_tests::status(args)
        } else if tool == "chrome_execute" {
            output_tests::mcp(json!({"status":"completed","data":{"uploaded":true}}))
        } else {
            panic!("unexpected browser tool: {tool}")
        }
    });
    let args = json!({"sessionId":"t","action":"files.upload","args":{"paths":["checked.txt"]}});
    assert!(
        super::gateway::call(&core.shared, "s", "chrome_execute", args.clone())
            .await
            .is_err()
    );
    let task = tokio::spawn(prepare(core.shared.clone(), args.clone()));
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
    let execution = task.await.unwrap().unwrap().unwrap();
    core.shared.access.observe_request(
        "session/approvalPolicy/update",
        "s",
        &json!({"approvalPolicy":"future-policy"}),
    );
    assert_eq!(
        super::check::mode(&core.shared, "s").as_deref(),
        Some("accept-edits")
    );
    assert!(execution.await.is_ok());
    assert!(
        super::gateway::call(&core.shared, "s", "chrome_execute", args)
            .await
            .is_err()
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

pub(super) async fn wait_for_card<T>(
    shared: &crate::core::Shared,
    task: &tokio::task::JoinHandle<T>,
) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(card) = tool_calls::open(shared).first() {
                return card.callback_id.clone();
            }
            assert!(!task.is_finished(), "the read must wait for a card");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the read must open its card")
}
