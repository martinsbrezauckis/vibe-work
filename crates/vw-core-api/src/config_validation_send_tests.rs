//! Regressions ensuring generic composer Send and sibling dispatch calls return the rule repair path.
//! Exercises `Core::execute` generic Call, `StartTurn`, stop admission, child ownership, model restore and recovery.
//! Depends on `config_validation`, `dispatch_compaction`, `vw_gate` and Core. Called by cargo test.

use std::path::Path;

use serde_json::{Value, json};
use vw_gate::GateError;

use super::from_gate;
use crate::CoreError;
#[cfg(unix)]
use crate::{Command, ErrorCode};

const BROKEN_TOML: &str = "[tools.bash]\npermission = \"sometimes\"\n";
#[cfg(unix)]
const SHORT_SENTENCE: &str = "tools.bash.permission: Input should be 'always', 'never' or 'ask'";
const RAW_SERVER_ERROR: &str = "Cannot load the Vibe config. tools: tools.bash: permission 'sometimes' is not one of 'always', 'never', 'ask'.";

const DECORATED_METHODS: [&str; 22] = [
    "session/start",
    "session/resume",
    "session/continue",
    "session/fork",
    "session/rewind",
    "session/read",
    "session/lease/subscribe",
    "config/read",
    "config/reload",
    "config/model/write",
    "runtime/read",
    "turn/start",
    "turn/retry",
    "turn/steer",
    "session/turn/enqueue",
    "session/turn/queue/replace",
    "session/turn/queue/resume",
    "session/shellCommand",
    "session/context/inject",
    "session/history/clear",
    "session/agent/update",
    "session/approvalPolicy/update",
];

fn broken_rule_gate_error(method: &str, data: &Value) -> GateError {
    GateError::Transport(vw_rpc::RpcError::Remote {
        method: method.into(),
        error: serde_json::from_value(json!({
            "code": "invalid_params",
            "message": RAW_SERVER_ERROR,
            "data": data,
        }))
        .unwrap(),
    })
}

fn expected_repair_message(config_path: &Path) -> String {
    format!(
        "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
        config_path.display()
    )
}

#[cfg(unix)]
fn assert_repair_error(error: &CoreError, expected_method: &str, expected_msg: &str) {
    assert_eq!(error.code, ErrorCode::ServerError, "{error:?}");
    assert_eq!(error.server_code.as_deref(), Some("invalid_params"));
    assert_eq!(error.method.as_deref(), Some(expected_method));
    assert_eq!(error.message, expected_msg);
    assert_eq!(error.repair, Some(crate::RepairTarget::AppConfig));
}

#[tokio::test]
async fn dispatch_compaction_and_from_gate_decorate_all_send_and_composer_siblings() {
    let core = crate::offline_core::start_with("config-rule-send-siblings", |_, root| {
        let home = root.join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), BROKEN_TOML).unwrap();
    })
    .await;
    let path = core.shared.instructions.own_home.join("config.toml");
    let expected = expected_repair_message(&path);

    for method in DECORATED_METHODS {
        let gate_err = broken_rule_gate_error(method, &json!({"kind": "configuration"}));
        let direct = from_gate(&core.shared, method, &gate_err);
        assert_eq!(direct.message, expected, "from_gate {method}");
        assert_eq!(direct.method.as_deref(), Some(method));

        let dispatched = crate::dispatch_compaction::failed(
            &core.shared,
            method,
            &json!({"sessionId": "saved-chat"}),
            None,
            &gate_err,
        )
        .await;
        assert_eq!(dispatched.message, expected, "dispatch {method}");
        assert_eq!(dispatched.method.as_deref(), Some(method));
    }

    let compact_err = broken_rule_gate_error("session/compact", &json!({"kind": "configuration"}));
    assert_eq!(
        from_gate(&core.shared, "session/compact", &compact_err).message,
        expected
    );
    let compact_dispatched = crate::dispatch_compaction::failed(
        &core.shared,
        "session/compact",
        &json!({"sessionId": "saved-chat"}),
        None,
        &compact_err,
    )
    .await;
    assert_eq!(
        compact_dispatched.message,
        format!(
            "Context compaction failed: {}. Send another message to continue.",
            expected.trim_end_matches('.')
        )
    );
    core.shutdown().await;
}

fn remote(method: &str, code: &str, message: &str, data: &Value) -> GateError {
    GateError::Transport(vw_rpc::RpcError::Remote {
        method: method.into(),
        error: serde_json::from_value(json!({"code": code, "message": message, "data": data}))
            .unwrap(),
    })
}

/// Only the broken rule Vibe reports gets the repair path: every other error keeps its code, text and method,
/// even while the config file on disk really contains the broken rule.
#[tokio::test]
async fn errors_that_are_not_the_broken_rule_pass_through_unchanged() {
    let core = crate::offline_core::start_with("config-rule-pass-through", |_, root| {
        let home = root.join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), BROKEN_TOML).unwrap();
    })
    .await;
    for method in DECORATED_METHODS.into_iter().chain(["session/compact"]) {
        let other_tool = RAW_SERVER_ERROR.replace("tools.bash", "tools.other");
        let errors = [
            GateError::InvalidParams {
                method: method.into(),
                detail: "message must be a list".into(),
            },
            GateError::ConfirmationDeclined {
                method: method.into(),
            },
            remote(method, "not_found", "Session not found", &Value::Null),
            // The right words under the wrong code are not Vibe's validation answer.
            remote(
                method,
                "internal_error",
                RAW_SERVER_ERROR,
                &json!({"kind": "configuration"}),
            ),
            remote(
                method,
                "invalid_params",
                "Cannot load the Vibe config. Failed to parse config.toml",
                &json!({"kind": "configuration"}),
            ),
            // A rule of another tool, which the config file does not break.
            remote(
                method,
                "invalid_params",
                &other_tool,
                &json!({"kind": "configuration"}),
            ),
            remote(
                method,
                "invalid_params",
                "Invalid params",
                &json!({"issues": [{"path": ["models", 0, "name"], "message": "Field required"}]}),
            ),
        ];
        for error in &errors {
            let decorated = from_gate(&core.shared, method, error);
            assert_eq!(decorated, CoreError::from_gate(method, error), "{method}");
            assert!(!decorated.message.contains("Open "), "{method}");
        }
    }
    core.shutdown().await;
}

#[cfg(unix)]
mod unix_send_tests {
    use super::*;
    use crate::Origin;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    const BROKEN_RULE_SERVER: &str = r#"#!/usr/bin/env python3
import json, sys

BROKEN = (
    "Cannot load the Vibe config. tools: tools.bash: "
    "permission 'sometimes' is not one of 'always', 'never', 'ask'."
)
FAIL_METHODS = {
    'config/read', 'session/read', 'runtime/read', 'turn/start', 'turn/retry',
    'turn/steer', 'session/turn/enqueue', 'session/turn/queue/resume',
    'session/shellCommand', 'session/compact', 'session/history/clear',
    'session/continue', 'session/fork', 'session/rewind', 'config/reload',
    'config/model/write', 'session/approvalPolicy/update',
}

for line in sys.stdin:
    frame = json.loads(line)
    msg = frame.get('message')
    if not msg or 'id' not in msg:
        continue
    method = msg.get('method')
    if method in FAIL_METHODS:
        body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
    elif method == 'initialize':
        body = {'result': {'serverInfo': {'name': 'rule-copy-send-test', 'version': '0'}}}
    elif method == 'session/list':
        body = {'result': {'items': [], 'nextCursor': None}}
    elif method == 'session/lease/subscribe':
        body = {'result': {'held': []}}
    else:
        body = {'result': {}}
    frame['message'] = {'jsonrpc': '2.0', 'id': msg['id'], **body}
    print(json.dumps(frame), flush=True)
"#;

    async fn start_core(
        server_script: &str,
        config_toml: &str,
    ) -> (tempfile::TempDir, PathBuf, crate::Core) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("vibe-home");
        std::fs::create_dir_all(&home).unwrap();
        let config_path = home.join("config.toml");
        std::fs::write(&config_path, config_toml).unwrap();
        let program = root.path().join("server.py");
        std::fs::write(&program, server_script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let core = Box::pin(crate::Core::start(
            vw_supervisor::SupervisorConfig::new(program, home, root.path().to_path_buf()),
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
        (root, config_path, core)
    }

    #[tokio::test]
    async fn reopened_still_loading_generic_turn_start_names_the_rule_repair_path() {
        let (_root, config_path, core) = start_core(BROKEN_RULE_SERVER, BROKEN_TOML).await;
        let expected = expected_repair_message(&config_path);

        for (id, mode) in [
            ("reopened-default", None),
            ("reopened-accept", Some("accept-edits")),
            ("reopened-full", Some("auto-approve")),
        ] {
            if let Some(agent_name) = mode {
                core.shared.access.observe_request(
                    "session/agent/update",
                    id,
                    &json!({"agentName": agent_name}),
                );
            }
            for origin in [Origin::Ui, Origin::DebugApi] {
                let err = core
                    .execute(
                        origin,
                        Command::Call {
                            method: "turn/start".into(),
                            params: json!({
                                "sessionId": id,
                                "message": [{"type": "text", "text": "hello"}]
                            }),
                            confirmation_token: None,
                        },
                    )
                    .await
                    .unwrap_err();
                assert_repair_error(&err, "session/read", &expected);
            }
            let typed_err = core
                .execute(
                    Origin::Ui,
                    Command::StartTurn {
                        session_id: id.into(),
                        message: vec![json!({"type": "text", "text": "hello"})],
                        client_user_message_id: None,
                    },
                )
                .await
                .unwrap_err();
            assert_repair_error(&typed_err, "session/read", &expected);
        }
        core.shutdown().await;
    }

    #[tokio::test]
    async fn reopened_still_loading_sibling_calls_name_the_rule_repair_path() {
        let (_root, config_path, core) = start_core(BROKEN_RULE_SERVER, BROKEN_TOML).await;
        let expected = expected_repair_message(&config_path);
        let msg = json!([{"type": "text", "text": "hello"}]);

        let cases: [(&str, Value); 17] = [
            ("turn/retry", json!({"sessionId": "saved-chat"})),
            ("session/resume", json!({"sessionId": "saved-chat"})),
            (
                "turn/steer",
                json!({"sessionId": "saved-chat", "expectedTurnId": "t1", "message": msg}),
            ),
            (
                "session/turn/enqueue",
                json!({"sessionId": "saved-chat", "message": msg}),
            ),
            (
                "session/turn/queue/resume",
                json!({"sessionId": "saved-chat"}),
            ),
            (
                "session/turn/queue/replace",
                json!({"sessionId": "saved-chat", "queueItemId": "q1", "message": msg}),
            ),
            (
                "session/shellCommand",
                json!({"sessionId": "saved-chat", "command": "pwd"}),
            ),
            ("session/compact", json!({"sessionId": "saved-chat"})),
            ("session/history/clear", json!({"sessionId": "saved-chat"})),
            (
                "session/context/inject",
                json!({"sessionId": "saved-chat", "content": "hi"}),
            ),
            (
                "session/rewind",
                json!({"sessionId": "saved-chat", "entryId": "e1"}),
            ),
            ("session/fork", json!({"sourceSessionId": "saved-chat"})),
            (
                "config/model/write",
                json!({"sessionId": "saved-chat", "sessionOnly": true, "modelAlias": "devstral", "reasoningEffort": "off"}),
            ),
            (
                "session/approvalPolicy/update",
                json!({"sessionId": "saved-chat", "approvalPolicy": "accept-edits"}),
            ),
            (
                "session/agent/update",
                json!({"sessionId": "saved-chat", "agentName": "accept-edits"}),
            ),
            ("runtime/read", json!({"sessionId": "saved-chat"})),
            ("loops/list", json!({"sessionId": "saved-chat"})),
        ];

        for (method, params) in cases {
            let err = core
                .execute(
                    Origin::Ui,
                    Command::Call {
                        method: method.into(),
                        params,
                        confirmation_token: None,
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::ServerError, "{method}: {err:?}");
            if method == "turn/steer" {
                // A detached steer is refused before a read or reopen, rather than reaching the broken config.
                assert_eq!(err.server_code.as_deref(), Some("stale_turn"));
                assert_eq!(err.method.as_deref(), Some("turn/steer"));
                assert!(!core.shared.channels.has_channel("saved-chat"));
            } else {
                assert_eq!(err.method.as_deref(), Some("session/read"), "{method}");
                assert_eq!(err.message, expected, "{method}");
                assert_eq!(err.repair, Some(crate::RepairTarget::AppConfig), "{method}");
            }
        }
        core.shutdown().await;
    }

    #[tokio::test]
    async fn reopened_child_ownership_and_interrupted_recovery_reads_name_the_rule_repair_path() {
        let server = r#"#!/usr/bin/env python3
import json, os, sys

BROKEN = (
    "Cannot load the Vibe config. tools: tools.bash: "
    "permission 'sometimes' is not one of 'always', 'never', 'ask'."
)
CWD = os.getcwd()
interrupted_once = set()

for line in sys.stdin:
    frame = json.loads(line)
    msg = frame.get('message')
    if not msg or 'id' not in msg:
        continue
    method = msg.get('method')
    params = msg.get('params') or {}
    sid = params.get('sessionId')
    if method == 'initialize':
        body = {'result': {'serverInfo': {'name': 'rule-copy-recovery-test', 'version': '0'}}}
    elif method == 'session/list':
        body = {'result': {'items': [], 'nextCursor': None}}
    elif method == 'session/lease/subscribe':
        body = {'result': {'held': []}}
    elif method == 'session/read' and sid == 'parent-chat':
        body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
    elif method == 'session/read' and sid == 'interrupted-chat':
        if 'interrupted' in interrupted_once:
            body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
        else:
            body = {'result': {'state': {
                'session': {'id': 'interrupted-chat', 'cwd': CWD, 'status': {'type': 'idle'}},
                'history': [],
                'turns': [{'id': 'old-turn', 'status': 'interrupted'}],
            }}}
    elif method == 'session/resume' and sid == 'interrupted-chat':
        body = {'result': {'state': {
            'session': {'id': 'interrupted-chat', 'cwd': CWD, 'status': {'type': 'idle'}},
            'history': [],
            'turns': [{'id': 'old-turn', 'status': 'interrupted'}],
        }}}
    elif method == 'turn/interrupt' and sid == 'interrupted-chat':
        interrupted_once.add('interrupted')
        body = {'result': {}}
    else:
        body = {'result': {}}
    frame['message'] = {'jsonrpc': '2.0', 'id': msg['id'], **body}
    print(json.dumps(frame), flush=True)
"#;
        let (root, config_path, core) = start_core(server, BROKEN_TOML).await;
        let expected = expected_repair_message(&config_path);

        let _ = core.shared.store.load(
            json!({
                "session": {
                    "id": "child-chat",
                    "cwd": root.path(),
                    "parentSessionId": "parent-chat",
                    "rootSessionId": "parent-chat",
                    "status": {"type": "idle"}
                },
                "history": [],
                "turns": []
            }),
            vw_session::LoadKind::New,
        );
        let child_err = core
            .execute(
                Origin::Ui,
                Command::Call {
                    method: "turn/steer".into(),
                    params: json!({
                        "sessionId": "child-chat",
                        "expectedTurnId": "t1",
                        "message": [{"type": "text", "text": "go"}]
                    }),
                    confirmation_token: None,
                },
            )
            .await
            .unwrap_err();
        // This child has no live channel: a stale steer must not reopen it just to read the broken config.
        assert_eq!(child_err.server_code.as_deref(), Some("stale_turn"));
        assert_eq!(child_err.method.as_deref(), Some("turn/steer"));
        assert!(!core.shared.channels.has_channel("child-chat"));

        crate::interrupted_send::prepare(&core, "interrupted-chat")
            .await
            .unwrap();
        let mut resumed =
            json!({"state": {"turns": [{"id": "old-turn", "status": "interrupted"}]}});
        let recovery_err = crate::interrupted_send::stop_recovered(
            &core.shared,
            "interrupted-chat",
            &mut resumed,
            &mut None,
        )
        .await
        .unwrap_err();
        assert_repair_error(&recovery_err, "session/read", &expected);
        core.shutdown().await;
    }

    const MODEL_RESTORE_SERVER: &str = r#"#!/usr/bin/env python3
import json, os, sys

BROKEN = (
    "Cannot load the Vibe config. tools: tools.bash: "
    "permission 'sometimes' is not one of 'always', 'never', 'ask'."
)
CWD = os.getcwd()
started = 0
pick_failed = set()
ready_seeded = False
ready_reads_after_seed = 0

for line in sys.stdin:
    frame = json.loads(line)
    msg = frame.get('message')
    if not msg or 'id' not in msg:
        continue
    method = msg.get('method')
    params = msg.get('params') or {}
    sid = params.get('sessionId') or ''
    if method == 'initialize':
        body = {'result': {'serverInfo': {'name': 'rule-copy-model-test', 'version': '0'}}}
    elif method == 'session/list':
        body = {'result': {'items': [], 'nextCursor': None}}
    elif method == 'session/lease/subscribe':
        body = {'result': {'held': []}}
    elif method == 'session/start':
        started += 1
        new_id = 'open-pick-chat' if started == 1 else 'open-ready-chat'
        body = {'result': {'state': {
            'session': {'id': new_id, 'cwd': CWD, 'status': {'type': 'idle'}},
            'history': [],
            'turns': [],
        }}}
    elif method == 'session/read':
        body = {'result': {'state': {
            'session': {'id': sid, 'cwd': CWD, 'status': {'type': 'idle'}},
            'history': [],
            'turns': [],
        }}}
    elif method == 'config/fields/read':
        body = {'result': {'fields': [
            {'name': 'models', 'value': [
                {'alias': 'devstral', 'name': 'devstral-latest', 'provider': 'mistral'},
                {'alias': 'broken', 'name': 'broken-model', 'provider': 'mistral'},
            ]},
            {'name': 'providers', 'value': [{'name': 'mistral', 'api_base': 'https://api.mistral.ai', 'api_key_env_var': 'MISTRAL_API_KEY'}]},
        ]}}
    elif method == 'config/model/write':
        if sid == 'open-ready-chat':
            ready_seeded = True
            body = {'result': {'runtime': {
                'config': {
                    'activeModel': {'alias': 'devstral', 'name': 'devstral-latest', 'displayName': 'Devstral', 'thinking': 'off'},
                    'models': [{'alias': 'devstral', 'name': 'devstral-latest', 'displayName': 'Devstral', 'provider': 'mistral', 'source': 'catalog'}],
                },
                'ready': True,
            }}}
        else:
            pick_failed.add(sid)
            body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
    elif method == 'runtime/read':
        if sid == 'open-pick-chat':
            if sid in pick_failed:
                body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
            else:
                body = {'result': {'runtime': {'config': {
                    'activeModel': {'alias': 'other', 'name': 'other-model', 'displayName': 'Other', 'thinking': 'off'},
                    'models': [{'alias': 'broken', 'name': 'broken-model', 'displayName': 'Broken', 'provider': 'mistral', 'source': 'catalog'}],
                }}, 'ready': True}}
        elif sid == 'open-ready-chat':
            if not ready_seeded:
                body = {'result': {'runtime': {'config': {
                    'activeModel': {'alias': 'devstral', 'name': 'devstral-latest', 'displayName': 'Devstral', 'thinking': 'off'},
                    'models': [{'alias': 'devstral', 'name': 'devstral-latest', 'displayName': 'Devstral', 'provider': 'mistral', 'source': 'catalog'}],
                }}, 'ready': True}}
            else:
                ready_reads_after_seed += 1
                if ready_reads_after_seed == 1:
                    body = {'result': {'runtime': {'config': {
                        'activeModel': {'alias': 'other', 'name': 'other-model', 'displayName': 'Other', 'thinking': 'off'},
                        'models': [],
                    }}, 'ready': True}}
                else:
                    body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
        else:
            body = {'result': {'runtime': {'config': {'models': []}}, 'ready': True}}
    elif method in ('turn/start', 'config/reload'):
        body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
    else:
        body = {'result': {}}
    frame['message'] = {'jsonrpc': '2.0', 'id': msg['id'], **body}
    print(json.dumps(frame), flush=True)
"#;

    #[tokio::test]
    async fn attached_send_model_pick_and_ready_runtime_name_the_rule_repair_path() {
        let (_root, config_path, core) = start_core(MODEL_RESTORE_SERVER, BROKEN_TOML).await;
        let expected = expected_repair_message(&config_path);

        core.execute(Origin::Ui, Command::StartSession { agent_config: None })
            .await
            .unwrap();
        let pick_err = core
            .execute(
                Origin::Ui,
                Command::Call {
                    method: "config/model/write".into(),
                    params: json!({
                        "sessionId": "open-pick-chat",
                        "sessionOnly": true,
                        "modelAlias": "broken",
                        "reasoningEffort": "off"
                    }),
                    confirmation_token: None,
                },
            )
            .await
            .unwrap_err();
        assert_repair_error(&pick_err, "config/model/write", &expected);

        core.execute(Origin::Ui, Command::StartSession { agent_config: None })
            .await
            .unwrap();
        core.execute(
            Origin::Ui,
            Command::Call {
                method: "config/model/write".into(),
                params: json!({
                    "sessionId": "open-ready-chat",
                    "sessionOnly": true,
                    "modelAlias": "devstral",
                    "reasoningEffort": "off"
                }),
                confirmation_token: None,
            },
        )
        .await
        .unwrap();

        let send_err = core
            .execute(
                Origin::Ui,
                Command::Call {
                    method: "turn/start".into(),
                    params: json!({
                        "sessionId": "open-ready-chat",
                        "message": [{"type": "text", "text": "hello"}]
                    }),
                    confirmation_token: None,
                },
            )
            .await
            .unwrap_err();
        assert_repair_error(&send_err, "runtime/read", &expected);
        core.shutdown().await;
    }

    #[tokio::test]
    async fn concurrent_reopened_chats_and_controls_preserve_rule_boundaries() {
        let (_root, config_path, core) = start_core(BROKEN_RULE_SERVER, BROKEN_TOML).await;
        let expected = expected_repair_message(&config_path);

        core.shared.access.observe_request(
            "session/agent/update",
            "chat-accept",
            &json!({"agentName": "accept-edits"}),
        );
        core.shared.access.observe_request(
            "session/agent/update",
            "chat-auto",
            &json!({"agentName": "auto-approve"}),
        );

        let (res_accept, res_auto) = tokio::join!(
            core.execute(
                Origin::Ui,
                Command::Call {
                    method: "turn/start".into(),
                    params: json!({"sessionId": "chat-accept", "message": [{"type": "text", "text": "one"}]}),
                    confirmation_token: None,
                },
            ),
            core.execute(
                Origin::Ui,
                Command::Call {
                    method: "turn/start".into(),
                    params: json!({"sessionId": "chat-auto", "message": [{"type": "text", "text": "two"}]}),
                    confirmation_token: None,
                },
            )
        );
        assert_repair_error(&res_accept.unwrap_err(), "session/read", &expected);
        assert_repair_error(&res_auto.unwrap_err(), "session/read", &expected);

        for control_toml in [
            "[tools.bash]\npermission = \"ask\"\n",
            "[tools.other]\npermission = \"sometimes\"\n",
            "[tools.bash]\npermission = \"sometimes\"\n[",
        ] {
            std::fs::write(&config_path, control_toml).unwrap();
            let err = core
                .execute(
                    Origin::Ui,
                    Command::Call {
                        method: "turn/start".into(),
                        params: json!({"sessionId": "chat-control", "message": [{"type": "text", "text": "hello"}]}),
                        confirmation_token: None,
                    },
                )
                .await
                .unwrap_err();
            assert_eq!(err.message, SHORT_SENTENCE, "{control_toml}");
            assert!(!err.message.contains("Open "), "{control_toml}");
            assert_eq!(err.repair, None, "{control_toml}");
        }
        std::fs::write(&config_path, BROKEN_TOML).unwrap();
        let other_kind = broken_rule_gate_error("session/read", &json!({"kind": "other"}));
        let mapped_other = from_gate(&core.shared, "session/read", &other_kind);
        assert!(mapped_other.message.contains(RAW_SERVER_ERROR));
        assert!(!mapped_other.message.contains("Open "));
        assert_eq!(mapped_other.repair, None);
        core.shutdown().await;
    }

    #[tokio::test]
    async fn empty_created_chat_not_found_still_proceeds() {
        let empty_server = r"#!/usr/bin/env python3
import json, os, sys

CWD = os.getcwd()
for line in sys.stdin:
    frame = json.loads(line)
    msg = frame.get('message')
    if not msg or 'id' not in msg:
        continue
    method = msg.get('method')
    if method == 'initialize':
        body = {'result': {'serverInfo': {'name': 'empty-not-found-test', 'version': '0'}}}
    elif method == 'session/list':
        body = {'result': {'items': [], 'nextCursor': None}}
    elif method == 'session/lease/subscribe':
        body = {'result': {'held': []}}
    elif method == 'session/read':
        body = {'error': {'code': 'not_found', 'message': 'Session not found'}}
    elif method == 'session/resume':
        body = {'result': {'state': {
            'session': {'id': 'empty-chat', 'cwd': CWD, 'status': {'type': 'idle'}},
            'history': [],
            'turns': [],
        }}}
    elif method == 'session/approvalPolicy/update':
        body = {'result': {'runtime': {'activeApprovalPolicy': {'name': 'accept-edits'}}}}
    elif method == 'runtime/read':
        body = {'result': {'runtime': {'config': {'models': []}}, 'ready': True}}
    elif method == 'turn/start':
        body = {'result': {'turn': {'id': 'turn-1', 'status': 'in_progress'}}}
    else:
        body = {'result': {}}
    frame['message'] = {'jsonrpc': '2.0', 'id': msg['id'], **body}
    print(json.dumps(frame), flush=True)
";
        let (empty_root, _empty_cfg, empty_core) = start_core(empty_server, BROKEN_TOML).await;
        empty_core.shared.plugin_refresh.created("empty-chat");
        let _ = empty_core.shared.store.load(
            json!({
                "session": {"id": "empty-chat", "cwd": empty_root.path(), "status": {"type": "idle"}},
                "history": [],
                "turns": []
            }),
            vw_session::LoadKind::New,
        );
        let reply = empty_core
            .execute(
                Origin::Ui,
                Command::Call {
                    method: "turn/start".into(),
                    params: json!({
                        "sessionId": "empty-chat",
                        "message": [{"type": "text", "text": "hello"}]
                    }),
                    confirmation_token: None,
                },
            )
            .await;
        assert!(
            reply.is_ok(),
            "empty created chat not_found must still proceed: {reply:?}"
        );
        empty_core.shutdown().await;
    }
}
