//! Native retry restores the saved chat model before forwarding for both the window and Debug API.
//! Uses the parent model-choice fixture and its recorded Vibe requests.

use super::{CHAT, Run, active, saved_large_4, start};
use serde_json::json;

#[tokio::test]
async fn retry_replays_the_saved_chat_model_and_thinking_before_the_turn() {
    let run = Box::pin(start("retry-saved-choice", &json!({}), "large-4")).await;
    let resumed = run
        .core
        .shared
        .gate
        .call(
            "session/resume",
            json!({"sessionId":CHAT,"agentConfig":{"approvalPolicy":"accept-edits"}}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        resumed.result["state"]["session"]["approvalPolicy"]["name"],
        "accept-edits"
    );
    let _ = run
        .core
        .shared
        .store
        .load(resumed.result["state"].clone(), vw_session::LoadKind::New)
        .unwrap();
    // Pick through Core so the durable choice has the resolved provider identity. Reopen
    // below simulates Vibe having resumed on the Settings default before this retry.
    let picked = run
        .core
        .execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                session_id: CHAT.into(),
                model_alias: Some("mistral-large-4-0".into()),
                model_name: None,
                model_display_name: None,
                reasoning_effort: Some("medium".into()),
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Reply { result: picked, .. } = picked else {
        panic!("expected model pick reply")
    };
    assert_ne!(picked["modelChoiceFallback"], true, "{picked}");
    let saved = run.saved();
    assert_eq!(saved["pending"]["alias"], "mistral-large-4-0", "{saved}");
    assert_eq!(saved["pending"]["effort"], "medium", "{saved}");
    assert!(
        saved["pending"]["provider_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty()),
        "the saved choice must bind to a provider before replay: {saved}"
    );
    let mut resumed_default = run.state();
    resumed_default["active"] = json!("mistral-medium-latest");
    resumed_default["thinking"] = json!("high");
    resumed_default["writes"] = json!([]);
    std::fs::write(run.home.join("state.json"), resumed_default.to_string()).unwrap();
    assert_eq!(active(&run.resumed().await).0, "mistral-medium-latest");
    let response = run.core.execute(
        crate::Origin::Ui,
        crate::Command::Call {
            method: "turn/retry".into(),
            params: json!({"sessionId":CHAT,"expectedTurnId":"failed-turn","idempotencyKey":"click"}),
            confirmation_token: None,
        },
    ).await.unwrap();
    let crate::CommandResult::Reply { result, .. } = response else {
        panic!("expected retry reply")
    };
    assert_eq!(result["turn"]["id"], "retry-turn");
    let state = run.state();
    assert_eq!(
        state["retry_requests"].as_array().unwrap().len(),
        1,
        "{state}"
    );
    assert_eq!(
        state["retry_requests"][0]["active"], "mistral-large-4-0",
        "{state}"
    );
    assert_eq!(state["retry_requests"][0]["thinking"], "medium", "{state}");
    assert_eq!(
        state["retry_requests"][0]["expected_turn_id"], "failed-turn",
        "{state}"
    );
    assert_eq!(
        state["retry_requests"][0]["writes_before_retry"],
        json!([["mistral-large-4-0", "medium"]]),
        "model write must precede retry: {state}"
    );
    run.finish().await;
}

/// Set up the same saved choice and runtime drift as the window Retry case above.
async fn prepare_saved_choice(run: &Run) {
    let resumed = run
        .core
        .shared
        .gate
        .call(
            "session/resume",
            json!({"sessionId":CHAT,"agentConfig":{"approvalPolicy":"accept-edits"}}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        resumed.result["state"]["session"]["approvalPolicy"]["name"],
        "accept-edits"
    );
    let _ = run
        .core
        .shared
        .store
        .load(resumed.result["state"].clone(), vw_session::LoadKind::New)
        .unwrap();
    let picked = run
        .core
        .execute(
            crate::Origin::Ui,
            crate::Command::PickModel {
                session_id: CHAT.into(),
                model_alias: Some("mistral-large-4-0".into()),
                model_name: None,
                model_display_name: None,
                reasoning_effort: Some("medium".into()),
            },
        )
        .await
        .unwrap();
    let crate::CommandResult::Reply { result: picked, .. } = picked else {
        panic!("expected model pick reply")
    };
    assert_ne!(picked["modelChoiceFallback"], true, "{picked}");
    let saved = run.saved();
    assert_eq!(saved["pending"]["alias"], "mistral-large-4-0", "{saved}");
    assert_eq!(saved["pending"]["effort"], "medium", "{saved}");
    let mut resumed_default = run.state();
    resumed_default["active"] = json!("mistral-medium-latest");
    resumed_default["thinking"] = json!("high");
    resumed_default["writes"] = json!([]);
    std::fs::write(run.home.join("state.json"), resumed_default.to_string()).unwrap();
    assert_eq!(active(&run.resumed().await).0, "mistral-medium-latest");
}

#[tokio::test]
async fn direct_debug_retry_replays_a_chat_choice() {
    let run = Box::pin(start(
        "retry-debug-direct",
        &saved_large_4("medium"),
        "large-4",
    ))
    .await;
    prepare_saved_choice(&run).await;
    let result = run.core.execute(
        crate::Origin::DebugApi,
        crate::Command::Call {
            method: "turn/retry".into(),
            params: json!({"sessionId":CHAT,"expectedTurnId":"failed-turn","idempotencyKey":"agent"}),
            confirmation_token: None,
        },
    ).await.unwrap();
    let crate::CommandResult::Reply { result, .. } = result else {
        panic!("expected retry reply")
    };
    assert_eq!(result["turn"]["id"], "retry-turn");
    let state = run.state();
    assert_eq!(
        state["retry_requests"].as_array().unwrap().len(),
        1,
        "{state}"
    );
    assert_eq!(
        state["retry_requests"][0]["active"], "mistral-large-4-0",
        "{state}"
    );
    assert_eq!(state["retry_requests"][0]["thinking"], "medium", "{state}");
    assert_eq!(
        state["retry_requests"][0]["expected_turn_id"], "failed-turn",
        "{state}"
    );
    assert_eq!(
        state["retry_requests"][0]["writes_before_retry"],
        json!([["mistral-large-4-0", "medium"]]),
        "{state}"
    );
    run.finish().await;
}

#[tokio::test]
async fn debug_driven_window_retry_replays_a_chat_choice() {
    let run = Box::pin(start(
        "retry-debug-driven-window",
        &saved_large_4("medium"),
        "large-4",
    ))
    .await;
    prepare_saved_choice(&run).await;
    run.core.set_window_drive(|| true);
    let result = run.core.execute(
        crate::Origin::Ui,
        crate::Command::Call {
            method: "turn/retry".into(),
            params: json!({"sessionId":CHAT,"expectedTurnId":"failed-turn","idempotencyKey":"agent-window"}),
            confirmation_token: None,
        },
    ).await.unwrap();
    let crate::CommandResult::Reply { result, .. } = result else {
        panic!("expected retry reply")
    };
    assert_eq!(result["turn"]["id"], "retry-turn");
    let state = run.state();
    assert_eq!(
        state["retry_requests"].as_array().unwrap().len(),
        1,
        "{state}"
    );
    assert_eq!(
        state["retry_requests"][0]["active"], "mistral-large-4-0",
        "{state}"
    );
    assert_eq!(state["retry_requests"][0]["thinking"], "medium", "{state}");
    assert_eq!(
        state["retry_requests"][0]["expected_turn_id"], "failed-turn",
        "{state}"
    );
    assert_eq!(
        state["retry_requests"][0]["writes_before_retry"],
        json!([["mistral-large-4-0", "medium"]]),
        "{state}"
    );
    run.finish().await;
}
