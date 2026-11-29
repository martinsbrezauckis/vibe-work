//! Core boundary regressions for personal and project skills. The wire requests are parsed from
//! JSON so this file compiles before the typed skills-local command exists (the red run).

use serde_json::{Value, json};

use crate::command::{Command, Origin};
use crate::error::ErrorCode;

fn command(request: &Value) -> Result<Command, serde_json::Error> {
    serde_json::from_value(json!({"type":"skillsLocal","request":request}))
}

#[test]
fn skills_local_has_closed_typed_actions_for_both_scopes() {
    for request in [
        json!({"op":"list"}),
        json!({"op":"list","projectRoot":null}),
        json!({"op":"read","name":"my-skill"}),
        json!({"op":"write","name":"my-skill","description":"When to use it","body":"Do this.","assets":{}}),
        json!({"op":"write","name":"my-skill","description":"When to use it","body":"Do this.","assets":{},"expectedVersion":null}),
        json!({"op":"write","name":"my-skill","description":"When to use it","body":"Do this.","assets":{"notes.txt":"keep"},"expectedVersion":"v1","projectRoot":"/tmp/picked"}),
        json!({"op":"setEnabled","name":"my-skill","enabled":false}),
        json!({"op":"delete","name":"my-skill"}),
    ] {
        assert!(
            command(&request).is_ok(),
            "typed request rejected: {request}"
        );
    }
    for request in [
        json!({"op":"list","trustWorkspace":true}),
        json!({"op":"list","projectRoot":42}),
        json!({"op":"read"}),
        json!({"op":"write","name":"my-skill","body":"Do it","assets":{}}),
        json!({"op":"write","name":"my-skill","description":"When","assets":{}}),
        json!({"op":"write","name":"my-skill","description":"When","body":"Do it"}),
        json!({"op":"write","name":"my-skill","description":"When","body":"Do it","assets":null}),
        json!({"op":"setEnabled","name":"my-skill"}),
        json!({"op":"write","name":"my-skill","description":"When","body":"Do it","assets":{},"enabled":false}),
        json!({"op":"delete","name":"my-skill","confirmationToken":"forged"}),
        json!({"op":"toggle","name":"my-skill"}),
    ] {
        assert!(
            command(&request).is_err(),
            "unknown field or action accepted: {request}"
        );
    }
}

#[tokio::test]
async fn unpicked_project_root_is_refused_before_any_server_call() {
    let core = crate::offline_core::start("skills-local-unknown-project").await;
    let unknown = core.shared.supervisor.work_dir().join("unpicked-project");
    std::fs::create_dir_all(&unknown).unwrap();
    let request = command(&json!({"op":"list","projectRoot":unknown})).unwrap();
    let error = core.execute(Origin::Ui, request).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Denied);
}

#[tokio::test]
async fn raw_local_skill_calls_cannot_bypass_typed_preflight_and_apply() {
    let core = crate::offline_core::start("skills-local-raw-call-denied").await;
    for method in [
        "skills/local/list",
        "skills/local/read",
        "skills/local/write",
        "skills/local/setEnabled",
        "skills/local/delete",
    ] {
        let error = core
            .execute(
                Origin::DebugApi,
                Command::Call {
                    method: method.to_owned(),
                    params: json!({}),
                    confirmation_token: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::Denied,
            "raw {method} was not blocked"
        );
        assert!(
            error.message.contains("skillsLocal"),
            "raw {method}: {error}"
        );
    }
}

#[tokio::test]
async fn create_does_not_write_when_merged_name_check_cannot_start() {
    let core = crate::offline_core::start("skills-local-helper-refused").await;
    let folder = core
        .shared
        .instructions
        .own_home
        .join("skills/helper-refused");
    let request = command(&json!({
        "op":"write",
        "name":"helper-refused",
        "description":"Only for this test",
        "body":"Do this.",
        "assets":{}
    }))
    .unwrap();
    let error = core.execute(Origin::Ui, request).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::ServerUnavailable);
    assert!(
        !folder.exists(),
        "a create wrote before the merged-name check"
    );
}
