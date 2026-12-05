//! A real pinned Vibe retry after a loopback provider failure, through Core's window origin.
//! The provider is scripted; Vibe owns the turn, retry eligibility, receipt and model request.

mod common;

use std::time::Duration;

use common::core::real_core_with_server;
use serde_json::{Value, json};
use vw_core_api::{Command, CommandResult, CoreEvent, Origin, SessionChange};

async fn call(core: &vw_core_api::Core, method: &str, params: Value) -> Value {
    let result = core
        .execute(
            Origin::Ui,
            Command::Call {
                method: method.to_owned(),
                params,
                confirmation_token: None,
            },
        )
        .await
        .unwrap_or_else(|error| panic!("{method}: {error:?}"));
    let CommandResult::Reply { result, .. } = result else {
        panic!("{method} did not return a Vibe reply")
    };
    result
}

async fn terminal_turn(
    events: &mut vw_core_api::CoreSubscription,
    expected_id: &str,
    expected_status: &str,
) -> Value {
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            if let Some(CoreEvent::Change {
                change: SessionChange::TurnUpserted { turn, .. },
                ..
            }) = events.next().await
                && turn["id"] == expected_id
                && turn["status"] == expected_status
            {
                return turn;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("turn {expected_id} never became {expected_status}"))
}

#[tokio::test]
async fn pinned_315_retry_recovers_503_on_saved_model_and_deduplicates_key() {
    let failing = serde_json::from_value(json!({
        "rules": [{"side": true, "reply": {"text": "Scripted title"}}],
        "default": {"status": 503, "error": "controlled first completion failure"}
    }))
    .unwrap();
    let (rig, model) = real_core_with_server(
        "turn-retry-native",
        &[],
        None,
        failing,
        |_| {},
        |config| {
            // One 503 must end the first turn, leaving the explicit retry to prove recovery.
            let path = config.vibe_home.join("config.toml");
            let original = std::fs::read_to_string(&path).unwrap();
            std::fs::write(path, format!("api_retry_max_elapsed_time = 0\n{original}")).unwrap();
        },
    )
    .await;
    assert_eq!(
        rig.core.status().vibe_version.as_deref(),
        Some(vw_public_tests::runtime::PIN.trim()),
        "this test requires the pinned Vibe handler"
    );
    let work = rig.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    rig.core.register_picked_folder(&work).unwrap();
    let session = rig
        .core
        .execute(
            Origin::Ui,
            Command::StartSession {
                agent_config: Some(
                    json!({"cwd": work, "approvalPolicy": "accept-edits", "trustWorkspace": true}),
                ),
            },
        )
        .await
        .unwrap();
    let CommandResult::Session { snapshot, .. } = session else {
        panic!("expected real session")
    };
    let id = snapshot.session_id;
    let selected = rig
        .core
        .execute(
            Origin::Ui,
            Command::PickModel {
                model_name: None,
                model_display_name: None,
                session_id: id.clone(),
                model_alias: Some("mistral-medium-3.5".into()),
                reasoning_effort: Some("high".into()),
            },
        )
        .await
        .unwrap();
    let CommandResult::Reply { result: picked, .. } = selected else {
        panic!("expected model pick")
    };
    assert_ne!(picked["modelChoiceFallback"], true, "{picked}");

    let mut events = rig.core.subscribe(Some(id.clone()));
    let first = call(
        &rig.core,
        "turn/start",
        json!({"sessionId": id, "message": [{"type": "text", "text": "Say recovery worked."}]}),
    )
    .await;
    let failed_id = first["turn"]["id"].as_str().unwrap().to_owned();
    let failed = terminal_turn(&mut events, &failed_id, "failed").await;
    assert_eq!(failed["retryable"], true, "{failed}");
    assert_eq!(failed["error"]["code"], "backend_error", "{failed}");
    let first_completions = model.seen().iter().filter(|request| request.stream).count();
    assert_eq!(first_completions, 1, "one HTTP 503 must end the first turn");

    model.set_script(
        serde_json::from_value(json!({
            "rules": [{"side": true, "reply": {"text": "Scripted title"}}],
            "default": {"text": "Recovery worked."}
        }))
        .unwrap(),
    );
    let key = "one-click-one-retry";
    let retry_params = json!({
        "sessionId": id,
        "expectedTurnId": failed_id,
        "idempotencyKey": key,
        "instructions": "Answer briefly."
    });
    let retry = call(&rig.core, "turn/retry", retry_params.clone()).await;
    let retry_id = retry["turn"]["id"].as_str().unwrap().to_owned();
    assert_ne!(retry_id, failed_id);
    let completed = terminal_turn(&mut events, &retry_id, "completed").await;
    assert_eq!(completed["retryable"], false, "{completed}");
    // The runtime may omit finalAnswer and history turnId. This unique scripted answer
    // is available only after the initial 503, so its assistant entry proves recovery.
    let read = call(
        &rig.core,
        "session/read",
        json!({"sessionId": id, "history": {"limit": 200}}),
    )
    .await;
    let history = read["state"]["history"]
        .as_array()
        .expect("session/read returned history");
    assert!(
        history.iter().any(|entry| {
            entry["type"] == "message"
                && entry["role"] == "assistant"
                && common::scripted_model::text_of(&entry["content"]) == "Recovery worked."
        }),
        "the retry turn must contain the provider's answer: {history:?}"
    );

    let requests = model.seen();
    let retry_request = requests
        .iter()
        .rev()
        .find(|request| request.stream)
        .expect("the retry reached the loopback provider");
    assert_eq!(retry_request.body["model"], "mistral-vibe-cli-latest");
    assert_eq!(retry_request.body["reasoning_effort"], "high");
    assert!(
        retry_request.last_user().contains("Answer briefly."),
        "native retry did not carry the extra instruction"
    );

    let runtime = call(&rig.core, "runtime/read", json!({"sessionId": id})).await;
    assert_eq!(
        runtime["runtime"]["config"]["activeModel"]["alias"],
        "mistral-medium-3.5"
    );
    assert_eq!(
        runtime["runtime"]["config"]["activeModel"]["thinking"],
        "high"
    );
    let before_duplicate = model.seen().iter().filter(|request| request.stream).count();
    assert_eq!(
        before_duplicate, 2,
        "retry must add one successful completion"
    );
    let duplicate = call(&rig.core, "turn/retry", retry_params).await;
    assert_eq!(duplicate["turn"]["id"], retry_id);
    let after_duplicate = model.seen().iter().filter(|request| request.stream).count();
    assert_eq!(
        after_duplicate, before_duplicate,
        "same key started another completion"
    );
    assert_eq!(
        rig.received()
            .iter()
            .filter(|method| method.as_str() == "turn/retry")
            .count(),
        2,
        "both retry calls must reach the real Vibe handler"
    );
    eprintln!(
        "PINNED_315_RETRY failed={failed_id} completed={retry_id} completions={before_duplicate} duplicate=no-new-completion model=mistral-medium-3.5 thinking=high history_reply_verified=true"
    );
    rig.core.shutdown().await;
}
