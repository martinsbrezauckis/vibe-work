//! Keeps Vibe's structured validation diagnosis in errors for both clients.
//! Dispatch and recovery add a repair location only when the app's config contains the rejected rule.
//! Reads bounded TOML; never includes config values or unrelated RPC error data in the message.
use serde_json::Value;
use vw_gate::GateError;
use vw_rpc::RpcError;

use crate::core::Shared;
use crate::error::CoreError;

const PERMISSION_VALUES: &str = "Input should be 'always', 'never' or 'ask'";

fn issues(error: &vw_protocol::ProtocolError) -> Option<&Vec<Value>> {
    (error.code.as_str() == "invalid_params")
        .then(|| error.data.as_option()?.get("issues")?.as_array())?
}

fn location(issue: &Value) -> Option<String> {
    let path = issue["path"].as_array()?;
    let parts: Option<Vec<_>> = path
        .iter()
        .map(|part| match part {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .collect();
    Some(parts?.join("."))
}

// Vibe 3.1.5 sends a configuration marker and this sentence instead of data.issues.
fn prose_permission(error: &vw_protocol::ProtocolError) -> Option<&str> {
    if error.code.as_str() != "invalid_params"
        || error.data.as_option()?.get("kind")?.as_str()? != "configuration"
    {
        return None;
    }
    let sentence = error
        .message
        .strip_prefix("Cannot load the Vibe config. tools: tools.")?;
    permission_sentence(sentence).map(|(tool, _)| tool)
}

fn permission_sentence(sentence: &str) -> Option<(&str, &str)> {
    let (tool, value) = sentence.split_once(": permission ")?;
    let value = value.strip_suffix(" is not one of 'always', 'never', 'ask'.")?;
    (tool.len() <= 256
        && !tool.is_empty()
        && tool
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && !value.is_empty())
    .then_some((tool, value))
}

// Vibe 3.1.5 propagates the config reload failure during Send as an internal error.
fn turn_start_permission(error: &vw_protocol::ProtocolError) -> Option<(&str, &str)> {
    if error.code.as_str() != "internal_error"
        || error.data.as_option()?.get("exceptionType")?.as_str()? != "InvalidConfigError"
    {
        return None;
    }
    let sentence = error.message.strip_prefix("tools: tools.")?;
    let (tool, value) = permission_sentence(sentence)?;
    let quote = value
        .chars()
        .next()
        .filter(|&ch| matches!(ch, '\'' | '"'))?;
    let value = value.strip_prefix(quote)?.strip_suffix(quote)?;
    // Compare the unescaped string form directly with the app file. An escaped representation could
    // otherwise match a different literal config value.
    (!value.contains([quote, '\\'])).then_some((tool, value))
}

/// The same field/message detail Vibe's own client renders, without dumping arbitrary error data.
pub(crate) fn detail(error: &vw_protocol::ProtocolError) -> Option<String> {
    if let Some(tool) = prose_permission(error) {
        return Some(format!("tools.{tool}.permission: {PERMISSION_VALUES}"));
    }
    let parts: Vec<_> = issues(error)?
        .iter()
        .filter_map(|issue| {
            let path = location(issue)?;
            let message = issue["message"].as_str()?;
            Some(if path.is_empty() {
                message.to_owned()
            } else {
                format!("{path}: {message}")
            })
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn supports_repair(method: &str) -> bool {
    matches!(
        method,
        "session/start"
            | "session/resume"
            | "session/continue"
            | "session/fork"
            | "session/rewind"
            | "session/lease/subscribe"
            | "session/read"
            | "config/read"
            | "config/reload"
            | "config/model/write"
            | "runtime/read"
            | "turn/start"
            | "turn/retry"
            | "turn/steer"
            | "session/turn/enqueue"
            | "session/turn/queue/replace"
            | "session/turn/queue/resume"
            | "session/shellCommand"
            | "session/compact"
            | "session/context/inject"
            | "session/history/clear"
            | "session/agent/update"
            | "session/approvalPolicy/update"
            | "session/list"
            | "session/markAsSeen"
            | "config/fields/read"
            | "account/read"
            | "identity/read"
    )
}

/// Adds the source and repair instruction to an open, native follow-up read or composer Send failure.
pub(crate) fn from_gate(shared: &Shared, method: &str, error: &GateError) -> CoreError {
    let mut failure = CoreError::from_gate(method, error);
    if !supports_repair(method) {
        return failure;
    }
    let GateError::Transport(RpcError::Remote {
        method: remote_method,
        error,
    }) = error
    else {
        return failure;
    };
    let structured = issues(error);
    let send_rule = (method == "turn/start" && remote_method == method)
        .then(|| turn_start_permission(error))
        .flatten();
    let reported_tool = prose_permission(error).or(send_rule.map(|(tool, _)| tool));
    if structured.is_none() && reported_tool.is_none() {
        return failure;
    }
    let path = shared.instructions.own_home.join("config.toml");
    let config = crate::default_model::read(&path)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok());
    let Some(config) = config else {
        return failure;
    };
    if let Some(tool) = reported_tool {
        let permission = config
            .get("tools")
            .and_then(toml::Value::as_table)
            .and_then(|tools| tools.get(tool))
            .and_then(|settings| settings.get("permission"));
        if permission.is_some_and(|value| {
            let actual = value.as_str();
            !matches!(actual, Some("always" | "never" | "ask"))
                && send_rule.is_none_or(|(_, reported)| actual == Some(reported))
        }) {
            failure.message = repair_message(&[Rejected::Permission(tool.to_owned())], &path);
            failure.repair = Some(crate::RepairTarget::AppConfig);
        }
        return failure;
    }
    let Some(issues) = structured else {
        return failure;
    };
    let mut rejected = Vec::new();
    let mut found_source = false;
    for issue in issues {
        let Some(field) = location(issue) else {
            continue;
        };
        let Some(message) = issue["message"].as_str() else {
            continue;
        };
        let before = rejected.len();
        // Vibe validates each tool separately: its issue path loses the tool's prefix.
        // Only name a permission rule here when it actually violates Vibe's reported enum.
        if field == "permission"
            && message == "Input should be 'always', 'never' or 'ask'"
            && let Some(tools) = config.get("tools").and_then(toml::Value::as_table)
        {
            for (tool, settings) in tools {
                if let Some(permission) = settings.get("permission")
                    && !matches!(permission.as_str(), Some("always" | "never" | "ask"))
                {
                    rejected.push(Rejected::Permission(tool.clone()));
                }
            }
        }
        if rejected.len() == before {
            rejected.push(Rejected::Other {
                field,
                message: message.to_owned(),
            });
        } else {
            found_source = true;
        }
    }
    if found_source {
        failure.message = repair_message(&rejected, &path);
        failure.repair = Some(crate::RepairTarget::AppConfig);
    }
    failure
}

/// A reported issue; only the permission variant has a verified source in the app's file.
enum Rejected {
    Permission(String),
    Other { field: String, message: String },
}

/// Adds one repair instruction for verified rules and keeps other diagnoses separate.
fn repair_message(rejected: &[Rejected], path: &std::path::Path) -> String {
    let mut problems = Vec::new();
    let mut other = Vec::new();
    for rule in rejected {
        match rule {
            Rejected::Permission(tool) => problems.push(format!(
                "The rule for tools.{tool}.permission in Vibe's settings file is not valid: it must be always, never or ask."
            )),
            Rejected::Other { field, message } => {
                let message = message.trim_end_matches('.');
                other.push(if field.is_empty() {
                    message.to_owned()
                } else {
                    format!("{field}: {message}")
                });
            }
        }
    }
    // A path that is not valid text cannot be shown; the file is still the app's own, so it is named by its role.
    let file = path.to_str().map_or_else(
        || "Vibe's settings file (config.toml)".to_owned(),
        str::to_owned,
    );
    let problems = crate::error::clip(&problems.join(" "), 600);
    let mut repair = format!(
        "{problems} The rule was not changed. Open {file} to fix the rule, then try again."
    );
    if !other.is_empty() {
        let remaining = 600_usize.saturating_sub(problems.len());
        let detail = crate::error::clip(&other.join("; "), remaining);
        if !detail.is_empty() {
            repair.push(' ');
            repair.push_str(&detail);
            repair.push('.');
        }
    }
    repair
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{detail, from_gate};

    fn broken_rule_error(method: &str) -> vw_gate::GateError {
        vw_gate::GateError::Transport(vw_rpc::RpcError::Remote {
            method: method.to_owned(),
            error: serde_json::from_value(json!({
                "code": "invalid_params",
                "message": "Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.",
                "data": {"kind": "configuration"}
            }))
            .unwrap(),
        })
    }

    #[tokio::test]
    async fn reopened_composer_send_names_the_rule_file_in_both_access_modes() {
        let core = crate::offline_core::start_with("config-rule-reopened-send", |_, root| {
            let home = root.join("vibe-home");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(
                home.join("config.toml"),
                "[tools.bash]\npermission = \"sometimes\"\n",
            )
            .unwrap();
        })
        .await;
        let path = core.shared.instructions.own_home.join("config.toml");
        let expected = format!(
            "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
            path.display()
        );
        for mode in ["accept-edits", "auto-approve"] {
            core.shared.access.observe_request(
                "session/agent/update",
                "saved-chat",
                &json!({"agentName":mode}),
            );
            // Ordinary composer Send forwards turn/start after an implicit session/resume.
            // The attach failure already carries session/resume; a later Send failure must too.
            for method in ["session/resume", "turn/start"] {
                let error = crate::dispatch_compaction::failed(
                    &core.shared,
                    method,
                    &json!({"sessionId":"saved-chat"}),
                    None,
                    &broken_rule_error(method),
                )
                .await;
                assert_eq!(error.message, expected, "{mode} {method}");
                assert_eq!(error.method.as_deref(), Some(method));
                assert_eq!(error.server_code.as_deref(), Some("invalid_params"));
            }
        }
        core.shutdown().await;
    }

    #[tokio::test]
    async fn native_start_followup_config_read_keeps_the_rule_repair_path() {
        let core =
            crate::offline_core::start_with("config-rule-native-start-followup", |_, root| {
                let home = root.join("vibe-home");
                std::fs::create_dir_all(&home).unwrap();
                std::fs::write(
                    home.join("config.toml"),
                    "[tools.bash]\npermission = \"sometimes\"\n",
                )
                .unwrap();
            })
            .await;
        let path = core.shared.instructions.own_home.join("config.toml");
        let actual = from_gate(
            &core.shared,
            "config/read",
            &broken_rule_error("config/read"),
        );
        assert_eq!(
            actual.message,
            format!(
                "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
                path.display()
            )
        );
        core.shutdown().await;
    }

    #[tokio::test]
    async fn persisted_reopen_followup_session_read_keeps_the_rule_repair_path() {
        let core =
            crate::offline_core::start_with("config-rule-persisted-reopen-followup", |_, root| {
                let home = root.join("vibe-home");
                std::fs::create_dir_all(&home).unwrap();
                std::fs::write(
                    home.join("config.toml"),
                    "[tools.bash]\npermission = \"sometimes\"\n",
                )
                .unwrap();
            })
            .await;
        let path = core.shared.instructions.own_home.join("config.toml");
        let actual = from_gate(
            &core.shared,
            "session/read",
            &broken_rule_error("session/read"),
        );
        assert_eq!(
            actual.message,
            format!(
                "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
                path.display()
            )
        );
        core.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_ui_followup_reads_show_the_same_repair_path_after_start_and_reopen() {
        use std::os::unix::fs::PermissionsExt;

        const SERVER: &str = r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    frame = json.loads(line)
    msg = frame.get('message')
    if not msg or 'id' not in msg:
        continue
    method = msg.get('method')
    if method in ('config/read', 'session/read'):
        body = {'error': {'code': 'invalid_params',
            'message': "Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.",
            'data': {'kind': 'configuration'}}}
    elif method == 'initialize':
        body = {'result': {'serverInfo': {'name': 'rule-copy-test', 'version': '0'}}}
    elif method == 'session/list':
        body = {'result': {'items': [], 'nextCursor': None}}
    else:
        body = {'result': {}}
    frame['message'] = {'jsonrpc': '2.0', 'id': msg['id'], **body}
    print(json.dumps(frame), flush=True)
"#;
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[tools.bash]\npermission = \"sometimes\"\n",
        )
        .unwrap();
        let program = root.path().join("server.py");
        std::fs::write(&program, SERVER).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let core = Box::pin(crate::Core::start(
            vw_supervisor::SupervisorConfig::new(program, home.clone(), root.path().to_path_buf()),
            std::sync::Arc::new(vw_supervisor::NoSecret),
            crate::refresh_notice_tests::AlwaysAllow,
            crate::CoreConfig {
                instructions: crate::InstructionsConfig {
                    cli_home: Some(root.path().join("cli")),
                },
                ..crate::CoreConfig::default()
            },
        ))
        .await
        .unwrap();
        core.shared
            .mock_mcp_refresh_guard
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = core.shared.store.load(
            json!({
                "session": {
                    "id": "detached-chat",
                    "cwd": root.path(),
                    "status": {"type": "idle"}
                },
                "history": [],
                "turns": []
            }),
            vw_session::LoadKind::New,
        );
        assert!(core.shared.store.view("detached-chat").is_some());
        let expected = format!(
            "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
            home.join("config.toml").display()
        );
        for (method, params) in [
            ("config/read", json!({})),
            ("session/read", json!({"sessionId":"saved-chat"})),
            ("config/read", json!({"sessionId":"detached-chat"})),
            ("runtime/read", json!({"sessionId":"detached-chat"})),
        ] {
            let error = core
                .forward(crate::Origin::Ui, method, params.clone(), None)
                .await
                .unwrap_err();
            assert_eq!(error.message, expected, "{method} {params}");
        }
        core.shutdown().await;
    }

    #[tokio::test]
    async fn followup_reads_only_name_the_config_when_the_reported_rule_is_wrong_there() {
        let core = crate::offline_core::start_with("config-rule-followup-controls", |_, root| {
            let home = root.join("vibe-home");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(
                home.join("config.toml"),
                "[tools.bash]\npermission = \"ask\"\n",
            )
            .unwrap();
        })
        .await;
        let path = core.shared.instructions.own_home.join("config.toml");
        let error = broken_rule_error("config/read");
        let expected_short = "tools.bash.permission: Input should be 'always', 'never' or 'ask'";
        assert_eq!(
            from_gate(&core.shared, "config/read", &error).message,
            expected_short
        );

        std::fs::write(&path, "[tools.other]\npermission = \"sometimes\"\n").unwrap();
        assert_eq!(
            from_gate(&core.shared, "config/read", &error).message,
            expected_short
        );

        std::fs::write(&path, "[tools.bash]\npermission = \"sometimes\"\n[").unwrap();
        assert_eq!(
            from_gate(&core.shared, "config/read", &error).message,
            expected_short
        );

        std::fs::write(&path, "[tools.bash]\npermission = \"sometimes\"\n").unwrap();
        let unrelated = vw_gate::GateError::Transport(vw_rpc::RpcError::Remote {
            method: "config/read".into(),
            error: serde_json::from_value(json!({
                "code":"invalid_params",
                "message":"Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.",
                "data":{"kind":"other"}
            }))
            .unwrap(),
        });
        assert!(
            !from_gate(&core.shared, "config/read", &unrelated)
                .message
                .contains("Open ")
        );
        core.shutdown().await;
    }

    #[tokio::test]
    async fn verified_prose_and_structured_paths_alone_carry_the_repair_marker() {
        let core = crate::offline_core::start_with("config-rule-repair-marker", |_, root| {
            let home = root.join("vibe-home");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(
                home.join("config.toml"),
                "[tools.bash]\npermission = \"sometimes\"\n",
            )
            .unwrap();
        })
        .await;
        let prose = broken_rule_error("config/read");
        let structured = vw_gate::GateError::Transport(vw_rpc::RpcError::Remote {
            method: "config/read".into(),
            error: serde_json::from_value(json!({
                "code": "invalid_params", "message": "Invalid params",
                "data": {"issues": [{"path": ["permission"], "message": "Input should be 'always', 'never' or 'ask'"}]}
            })).unwrap(),
        });
        for error in [&prose, &structured] {
            let result = from_gate(&core.shared, "config/read", error);
            assert_eq!(result.repair, Some(crate::RepairTarget::AppConfig));
            assert!(
                result
                    .message
                    .contains("The rule for tools.bash.permission")
            );
        }
        std::fs::write(
            core.shared.instructions.own_home.join("config.toml"),
            "[tools.bash]\npermission = \"ask\"\n",
        )
        .unwrap();
        for error in [&prose, &structured] {
            assert_eq!(from_gate(&core.shared, "config/read", error).repair, None);
        }
        core.shutdown().await;
    }

    /// Only the verified rule is attributed to the app's file; other issues stay Vibe's diagnosis.
    #[tokio::test]
    async fn a_permission_rule_and_another_rejected_rule_share_one_repair_sentence() {
        let core = crate::offline_core::start_with("config-rule-two-rules", |_, root| {
            let home = root.join("vibe-home");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(
                home.join("config.toml"),
                "[tools.bash]\npermission = \"sometimes\"\n",
            )
            .unwrap();
        })
        .await;
        let path = core.shared.instructions.own_home.join("config.toml");
        let error = vw_gate::GateError::Transport(vw_rpc::RpcError::Remote {
            method: "session/list".into(),
            error: serde_json::from_value(json!({
                "code": "invalid_params",
                "message": "Invalid params",
                "data": {"issues": [
                    {"path": ["permission"], "message": "Input should be 'always', 'never' or 'ask'"},
                    {"path": ["models", 0, "name"], "message": "Field required."}
                ]}
            }))
            .unwrap(),
        });
        assert_eq!(
            from_gate(&core.shared, "session/list", &error).message,
            format!(
                "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again. models.0.name: Field required.",
                path.display()
            )
        );
        core.shutdown().await;
    }

    /// The generic file name is for one case only: the app's own file holds the rule, but its path is not text.
    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_text_names_the_file_by_its_role() {
        use std::os::unix::ffi::OsStrExt as _;
        let rejected = [super::Rejected::Permission("bash".to_owned())];
        let odd = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/home/\xff/vibe/config.toml"));
        assert_eq!(
            super::repair_message(&rejected, odd),
            "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open Vibe's settings file (config.toml) to fix the rule, then try again."
        );
        assert_eq!(
            super::repair_message(&rejected, std::path::Path::new("/home/u/vibe/config.toml")),
            "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open /home/u/vibe/config.toml to fix the rule, then try again."
        );
    }

    #[test]
    fn vibe_315_config_permission_error_names_the_rule() {
        let error = serde_json::from_value(json!({
            "code": "invalid_params",
            "message": "Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.",
            "data": {"kind": "configuration"}
        }))
        .unwrap();
        assert_eq!(
            detail(&error).as_deref(),
            Some("tools.bash.permission: Input should be 'always', 'never' or 'ask'")
        );
    }

    #[test]
    fn unrelated_config_errors_keep_their_original_shape() {
        let permission = "Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.";
        for (code, message, data) in [
            (
                "invalid_params",
                "Cannot load the Vibe config. Failed to parse config.toml",
                json!({"kind": "configuration"}),
            ),
            (
                "invalid_params",
                "Cannot load the Vibe config. tools: tools.bash: default_timeout is too high",
                json!({"kind": "configuration"}),
            ),
            ("invalid_params", permission, json!({"kind": "other"})),
            (
                "internal_error",
                permission,
                json!({"kind": "configuration"}),
            ),
            (
                "invalid_params",
                "tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.",
                json!({"kind": "configuration"}),
            ),
        ] {
            let error = serde_json::from_value(json!({
                "code": code,
                "message": message,
                "data": data
            }))
            .unwrap();
            assert_eq!(detail(&error), None);
        }
        let missing_data = serde_json::from_value(json!({
            "code": "invalid_params",
            "message": permission
        }))
        .unwrap();
        assert_eq!(detail(&missing_data), None);
    }
}

#[cfg(test)]
#[path = "config_validation_send_tests.rs"]
mod send_tests;

#[cfg(test)]
#[path = "config_validation_turn_start_tests.rs"]
mod turn_start_tests;
