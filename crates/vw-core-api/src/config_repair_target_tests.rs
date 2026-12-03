//! The repair target of a config repair notice is set where the core writes the repair sentence, and nowhere else:
//! every route that uses the sentence carries it, no other error does (also not one whose text holds the same
//! sentence), and on the wire it is a name, never a path.
//! Depends on `config_validation`, `dispatch_compaction`, `vw_gate` and Core. Called by cargo test.

use serde_json::{Value, json};
use vw_gate::GateError;

use crate::config_validation::from_gate;
use crate::{CoreError, RepairTarget};

const BROKEN_TOML: &str = "[tools.bash]\npermission = \"sometimes\"\n";
const RAW_SERVER_ERROR: &str = "Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.";
fn repair_sentence(path: &std::path::Path) -> String {
    format!(
        "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
        path.display()
    )
}

/// Routes that decorate a failure (the same list `from_gate` accepts), one of each family.
const ROUTES: [&str; 8] = [
    "session/start",
    "session/resume",
    "session/read",
    "config/read",
    "runtime/read",
    "turn/start",
    "session/shellCommand",
    "session/compact",
];

fn remote(method: &str, code: &str, message: &str, data: &Value) -> GateError {
    GateError::Transport(vw_rpc::RpcError::Remote {
        method: method.into(),
        error: serde_json::from_value(json!({"code": code, "message": message, "data": data}))
            .unwrap(),
    })
}

async fn core_with_broken_rule(name: &str) -> crate::Core {
    crate::offline_core::start_with(name, |_, root| {
        let home = root.join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), BROKEN_TOML).unwrap();
    })
    .await
}

#[tokio::test]
async fn every_route_that_writes_the_repair_sentence_carries_the_target() {
    let core = core_with_broken_rule("repair-target-carried").await;
    let path = core.shared.instructions.own_home.join("config.toml");
    let sentence = repair_sentence(&path);
    let prose = json!({"kind": "configuration"});
    let structured = json!({"issues": [
        {"path": ["permission"], "message": "Input should be 'always', 'never' or 'ask'"}
    ]});
    for method in ROUTES {
        for (data, what) in [(&prose, "prose"), (&structured, "issues")] {
            let gate = remote(method, "invalid_params", RAW_SERVER_ERROR, data);
            let direct = from_gate(&core.shared, method, &gate);
            assert_eq!(direct.message, sentence, "{what} {method}");
            assert_eq!(
                direct.repair,
                Some(RepairTarget::AppConfig),
                "{what} {method}"
            );
            let dispatched = crate::dispatch_compaction::failed(
                &core.shared,
                method,
                &json!({"sessionId": "saved-chat"}),
                None,
                &gate,
            )
            .await;
            assert_eq!(
                dispatched.repair,
                Some(RepairTarget::AppConfig),
                "dispatch {what} {method}"
            );
        }
    }
    // On the wire it is a name, and the sentence keeps its path.
    let gate = remote("session/start", "invalid_params", RAW_SERVER_ERROR, &prose);
    let wire = serde_json::to_value(from_gate(&core.shared, "session/start", &gate)).unwrap();
    assert_eq!(wire["repair"], "appConfig");
    assert_eq!(wire["message"], sentence.as_str());
    core.shutdown().await;
}

#[tokio::test]
async fn other_errors_carry_no_target_also_when_their_text_names_the_file() {
    let core = core_with_broken_rule("repair-target-absent").await;
    let path = core.shared.instructions.own_home.join("config.toml");
    let sentence = repair_sentence(&path);
    for method in ROUTES {
        let other_tool = RAW_SERVER_ERROR.replace("tools.bash", "tools.other");
        let errors = [
            // The same sentence arriving as text from the server: no marker, no issues.
            remote(method, "internal_error", &sentence, &json!({})),
            remote(
                method,
                "invalid_params",
                &sentence,
                &json!({"kind": "other"}),
            ),
            // A configuration marker for a rule the file on disk does not break.
            remote(
                method,
                "invalid_params",
                &other_tool,
                &json!({"kind": "configuration"}),
            ),
            // Issues about another field.
            remote(
                method,
                "invalid_params",
                "bad value",
                &json!({"issues": [{"path": ["theme"], "message": "bad value"}]}),
            ),
            GateError::InvalidParams {
                method: method.into(),
                detail: "message must be a list".into(),
            },
        ];
        for gate in errors {
            let direct = from_gate(&core.shared, method, &gate);
            assert_eq!(direct.repair, None, "{method}: {direct:?}");
            let dispatched = crate::dispatch_compaction::failed(
                &core.shared,
                method,
                &json!({"sessionId": "saved-chat"}),
                None,
                &gate,
            )
            .await;
            assert_eq!(dispatched.repair, None, "dispatch {method}: {dispatched:?}");
            let wire = serde_json::to_value(&direct).unwrap();
            assert!(wire.get("repair").is_none(), "{wire}");
        }
        // A server text that holds the sentence stays as the server wrote it, and still carries no target.
        let text = from_gate(
            &core.shared,
            method,
            &remote(method, "internal_error", &sentence, &json!({})),
        );
        assert!(
            text.message.contains(&sentence),
            "{method}: {}",
            text.message
        );
        assert_eq!(text.repair, None);
    }
    core.shutdown().await;
}

#[test]
fn an_error_built_by_hand_has_no_target() {
    let error = CoreError::new(crate::ErrorCode::Internal, "x");
    assert_eq!(error.repair, None);
    assert!(
        serde_json::to_value(&error)
            .unwrap()
            .get("repair")
            .is_none()
    );
}
