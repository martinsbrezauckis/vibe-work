//! Whole-chat Stop against a native lease watch whose cached snapshot predates the attachment.

use std::{os::unix::fs::PermissionsExt, sync::Arc, time::Duration};

use serde_json::json;

use crate::{Command, CommandResult, Core, CoreConfig, CoreError, ErrorCode, Origin};

const SERVER: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sys

home = pathlib.Path(os.environ["VIBE_HOME"])
scenario = (home / "lease-scenario").read_text()
watch = None

def send(channel, message):
    print(json.dumps({"channelId": channel, "message": message}), flush=True)

def lease(session, holder):
    send(watch, {"jsonrpc": "2.0", "method": "session/lease/updated",
                 "params": {"sessionId": session, "leaseHolder": holder}})

for line in sys.stdin:
    frame = json.loads(line)
    channel = frame["channelId"]
    request = frame["message"]
    if request is None:
        send(channel, None)
        continue
    if "id" not in request:
        continue
    method = request["method"]
    result = {}
    if method == "initialize":
        result = {"serverInfo": {"name": "lease-fixture", "version": "0"}}
    elif method == "session/list":
        result = {"items": []}
    elif method == "session/lease/subscribe":
        watch = channel
        rows = [{"sessionId": "chat", "leaseHolder": {"processId": os.getpid()}}]
        result = {"held": rows if scenario == "held-without-release" else []}
    elif method == "session/stop":
        (home / "native-stop").touch()
        result = {"closed": True}
    send(channel, {"jsonrpc": "2.0", "id": request["id"], "result": result})
    if method == "session/lease/subscribe":
        lease("other-chat", {"processId": os.getpid()})
        lease("other-chat", None)
        if scenario == "delayed-hold":
            lease("chat", {"processId": os.getpid()})
        elif scenario == "ended-watch":
            send(watch, {"jsonrpc": "2.0", "method": "session/lease/ended", "params": {}})
    elif method == "session/stop":
        if scenario == "delayed-hold":
            lease("chat", None)
        send(channel, None)
"#;

async fn stop_with_lease_watch(scenario: &str) -> Result<CommandResult, CoreError> {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("vibe");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("lease-scenario"), scenario).unwrap();
    let program = dir.path().join("server.py");
    std::fs::write(&program, SERVER).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let core = Box::pin(Core::start(
        vw_supervisor::SupervisorConfig::new(program, home.clone(), dir.path().to_path_buf()),
        Arc::new(vw_supervisor::NoSecret),
        crate::refresh_notice_tests::AlwaysAllow,
        CoreConfig {
            instructions: crate::InstructionsConfig {
                cli_home: Some(dir.path().join("cli")),
            },
            ..CoreConfig::default()
        },
    ))
    .await
    .unwrap();
    let attached = core
        .shared
        .supervisor
        .open_channel(Duration::from_secs(10))
        .await
        .unwrap();
    let key = (attached.generation, attached.conn.channel_id().unwrap());
    core.shared
        .channels
        .bind_test_peer("chat", attached.conn, key);
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"chat","status":{"type":"idle"}},"eventId":0,
                "turns":[],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let result = core
        .execute(
            Origin::Ui,
            Command::StopSession {
                session_id: "chat".to_owned(),
            },
        )
        .await;
    core.shutdown().await;
    assert!(
        home.join("native-stop").exists(),
        "native Stop must still run"
    );
    result
}

#[tokio::test]
async fn stale_lease_snapshot_waits_for_the_attached_chat() {
    let result = stop_with_lease_watch("delayed-hold")
        .await
        .expect("the watch reported this chat held before Stop and released afterward");
    assert!(matches!(result, CommandResult::Reply { result, .. } if result["stopped"] == true));
}

#[tokio::test]
async fn an_ended_watch_cannot_confirm_release_of_an_unseen_lease() {
    let error = stop_with_lease_watch("ended-watch")
        .await
        .expect_err("updates for another chat must not confirm Stop");
    assert_eq!(error.code, ErrorCode::ServerUnavailable);
    assert_eq!(error.message, crate::error::STOP_UNCONFIRMED_MESSAGE);
}

#[tokio::test]
async fn a_lease_that_stays_held_after_native_stop_is_unconfirmed() {
    let error = stop_with_lease_watch("held-without-release")
        .await
        .expect_err("the chat must still own its native lease");
    assert_eq!(error.code, ErrorCode::ServerUnavailable);
    assert_eq!(error.message, crate::error::STOP_UNCONFIRMED_MESSAGE);
}
