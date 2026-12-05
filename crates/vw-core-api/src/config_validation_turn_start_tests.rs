//! Exercises Send's config repair through dispatch with the pinned Vibe turn/start error envelope.

use serde_json::{Value, json};
use vw_gate::GateError;

use super::from_gate;
use crate::{CoreError, ErrorCode, RepairTarget};

const SEND: &str = "turn/start";
const RAW_MESSAGE: &str =
    "tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.";
const BROKEN_TOML: &str = "[tools.bash]\npermission = \"sometimes\"\n";

fn turn_start_error() -> Value {
    // Captured from Vibe 3.1.5 after creating the chat and then writing BROKEN_TOML.
    json!({
        "code": "internal_error",
        "message": RAW_MESSAGE,
        "data": {"exceptionType": "InvalidConfigError"}
    })
}

fn remote(method: &str, error: Value) -> GateError {
    GateError::Transport(vw_rpc::RpcError::Remote {
        method: method.into(),
        error: serde_json::from_value(error).unwrap(),
    })
}

async fn start_core(name: &str) -> crate::Core {
    crate::offline_core::start_with(name, |_, root| {
        let home = root.join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), BROKEN_TOML).unwrap();
    })
    .await
}

#[tokio::test]
async fn turn_start_internal_error_names_the_rejected_rule_file_and_repair() {
    let core = start_core("config-rule-turn-start").await;
    let path = core.shared.instructions.own_home.join("config.toml");
    let before_send = std::fs::read_to_string(&path).unwrap();
    let expected = format!(
        "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
        path.display()
    );
    let error = crate::dispatch_compaction::failed(
        &core.shared,
        SEND,
        &json!({"sessionId":"saved-chat"}),
        None,
        &remote(SEND, turn_start_error()),
    )
    .await;
    let after_send = std::fs::read_to_string(path).unwrap();
    core.shutdown().await;

    assert_eq!(error.code, ErrorCode::ServerError);
    assert_eq!(error.server_code.as_deref(), Some("internal_error"));
    assert_eq!(error.method.as_deref(), Some(SEND));
    assert_eq!(error.message, expected);
    assert_eq!(error.repair, Some(RepairTarget::AppConfig));
    assert_eq!(after_send, before_send);
}

#[tokio::test]
async fn turn_start_keeps_other_error_shapes_unchanged() {
    let core = start_core("config-rule-turn-start-shapes").await;
    for (field, value) in [
        ("message", json!("A different config error")),
        (
            "message",
            json!(RAW_MESSAGE.replace("tools.bash", "tools.other")),
        ),
        (
            "message",
            json!(RAW_MESSAGE.replace("'sometimes'", "'ask'")),
        ),
        ("code", json!("invalid_params")),
        ("data", json!({"exceptionType": "RuntimeError"})),
        ("data", Value::Null),
    ] {
        let mut wire = turn_start_error();
        wire[field] = value;
        let error = remote(SEND, wire);
        assert_eq!(
            from_gate(&core.shared, SEND, &error),
            CoreError::from_gate(SEND, &error),
            "{error:?}"
        );
    }

    let unrelated = remote(
        SEND,
        json!({
            "code": "internal_error",
            "message": "Unexpected server failure",
            "data": {"exceptionType": "RuntimeError"},
        }),
    );
    assert_eq!(
        from_gate(&core.shared, SEND, &unrelated),
        CoreError::from_gate(SEND, &unrelated)
    );

    for method in ["session/start", SEND] {
        let error = remote("session/start", turn_start_error());
        assert_eq!(
            from_gate(&core.shared, method, &error),
            CoreError::from_gate(method, &error)
        );
    }
    core.shutdown().await;
}

#[tokio::test]
async fn turn_start_requires_the_rejected_rule_in_the_app_config() {
    let core = start_core("config-rule-turn-start-local").await;
    let path = core.shared.instructions.own_home.join("config.toml");
    let error = remote(SEND, turn_start_error());
    let original = CoreError::from_gate(SEND, &error);
    for config in [
        "[tools.bash]\npermission = \"always\"\n",
        "[tools.bash]\npermission = \"never\"\n",
        "[tools.bash]\npermission = \"ask\"\n",
        "[tools.bash]\npermission = \"different invalid value\"\n",
        "[tools.bash]\n",
        "[tools.other]\npermission = \"sometimes\"\n",
        "",
        "[tools.bash]\npermission = \"sometimes\"\n[",
    ] {
        std::fs::write(&path, config).unwrap();
        assert_eq!(from_gate(&core.shared, SEND, &error), original, "{config}");
    }
    for tool in ["ba/sh".to_owned(), "x".repeat(257)] {
        std::fs::write(
            &path,
            format!("[tools.\"{tool}\"]\npermission = \"sometimes\"\n"),
        )
        .unwrap();
        let mut wire = turn_start_error();
        wire["message"] = json!(RAW_MESSAGE.replace("tools.bash", &format!("tools.{tool}")));
        let error = remote(SEND, wire);
        assert_eq!(
            from_gate(&core.shared, SEND, &error),
            CoreError::from_gate(SEND, &error)
        );
    }
    std::fs::remove_file(path).unwrap();
    assert_eq!(from_gate(&core.shared, SEND, &error), original);
    core.shutdown().await;
}
