//! The chat list, the mark-as-seen call and the settings reads that name no chat show the same repair sentence as
//! every other route when Vibe rejects a tool rule that the app's own config file holds.
//! Depends on a scripted Vibe server (a small Python script) and the real core; unix only.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use serde_json::json;

use crate::{Command, Origin};

const BROKEN_TOML: &str = "[tools.bash]\npermission = \"sometimes\"\n";
const OK_TOML: &str = "[tools.bash]\npermission = \"ask\"\n";
const SHORT: &str = "tools.bash.permission: Input should be 'always', 'never' or 'ask'";

/// Fails the three kinds of call under test with Vibe's own words once the file `fail` exists in its folder.
const SERVER: &str = r#"#!/usr/bin/env python3
import json, os, sys

BROKEN = (
    "Cannot load the Vibe config. tools: tools.bash: "
    "permission 'sometimes' is not one of 'always', 'never', 'ask'."
)
CWD = os.getcwd()
FAILING = {'session/list', 'session/markAsSeen', 'config/fields/read', 'account/read', 'identity/read'}

for line in sys.stdin:
    frame = json.loads(line)
    msg = frame.get('message')
    if not msg or 'id' not in msg:
        continue
    method = msg.get('method')
    if method in FAILING and os.path.exists('fail'):
        body = {'error': {'code': 'invalid_params', 'message': BROKEN, 'data': {'kind': 'configuration'}}}
    elif method == 'initialize':
        body = {'result': {'serverInfo': {'name': 'rule-routes-test', 'version': '0'}}}
    elif method == 'session/list':
        body = {'result': {'items': [], 'nextCursor': None}}
    elif method == 'session/lease/subscribe':
        body = {'result': {'held': []}}
    elif method == 'session/start':
        body = {'result': {'state': {
            'session': {'id': 'helper-chat', 'cwd': CWD, 'status': {'type': 'idle'}},
            'history': [],
            'turns': [],
        }}}
    else:
        body = {'result': {}}
    frame['message'] = {'jsonrpc': '2.0', 'id': msg['id'], **body}
    print(json.dumps(frame), flush=True)
"#;

async fn start(config_toml: &str) -> (tempfile::TempDir, std::path::PathBuf, crate::Core) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("vibe-home");
    std::fs::create_dir_all(&home).unwrap();
    let config_path = home.join("config.toml");
    std::fs::write(&config_path, config_toml).unwrap();
    let program = root.path().join("server.py");
    std::fs::write(&program, SERVER).unwrap();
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
    std::fs::write(root.path().join("fail"), "").unwrap();
    (root, config_path, core)
}

async fn failures(core: &crate::Core) -> Vec<(&'static str, crate::CoreError)> {
    let mut found = Vec::new();
    let listed = core
        .execute(
            Origin::Ui,
            Command::ListSessions {
                limit: None,
                cursor: None,
                include_archived: None,
            },
        )
        .await
        .unwrap_err();
    found.push(("session/list", listed));
    for (method, params) in [
        ("session/markAsSeen", json!({"sessionId": "saved-chat"})),
        ("config/fields/read", json!({})),
        ("account/read", json!({})),
        ("identity/read", json!({})),
    ] {
        let error = core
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
        found.push((method, error));
    }
    found
}

#[tokio::test]
async fn list_mark_as_seen_and_settings_reads_name_the_rule_repair_path() {
    let (_root, config_path, core) = start(BROKEN_TOML).await;
    let expected = format!(
        "The rule for tools.bash.permission in Vibe's settings file is not valid: it must be always, never or ask. The rule was not changed. Open {} to fix the rule, then try again.",
        config_path.display()
    );
    for (method, error) in failures(&core).await {
        assert_eq!(error.message, expected, "{method}");
        assert_eq!(error.server_code.as_deref(), Some("invalid_params"));
    }
    core.shutdown().await;
}

/// The sentence names the app's file only when that file really holds the rule Vibe rejected.
#[tokio::test]
async fn the_same_routes_keep_the_short_diagnosis_when_the_file_is_not_the_cause() {
    let (_root, _config_path, core) = start(OK_TOML).await;
    for (method, error) in failures(&core).await {
        assert_eq!(error.message, SHORT, "{method}");
    }
    core.shutdown().await;
}
