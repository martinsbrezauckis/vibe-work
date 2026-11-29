//! The bounded Stop fallback over a disposable multiplex process with an unanswered child spawn.
//! The fixture controls RPC responses; its child tool is a real process in the supervisor's group.

use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::{Command, Core, CoreConfig, ErrorCode, Origin};

const SERVER: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
home = pathlib.Path(os.environ['VIBE_HOME'])
def reply(frame, result):
    print(json.dumps({'channelId':frame['channelId'], 'message':{
        'jsonrpc':'2.0', 'id':frame['message']['id'], 'result':result}}), flush=True)
for line in sys.stdin:
    frame = json.loads(line)
    message = frame['message']
    if message is None:
        print(json.dumps(frame), flush=True)
        continue
    if 'id' not in message:
        continue
    method = message['method']
    with (home / 'calls').open('a') as log:
        log.write(f'{os.getpid()} {method}\n')
    if method == 'initialize':
        result = {'serverInfo':{'name':'stop-child-fixture','version':'3.1.5'}}
    elif method == 'session/list':
        result = {'items':[], 'nextCursor':None, 'previousCursor':None}
    elif method == 'session/lease/subscribe':
        result = {'held':[]}
    elif method == 'session/start':
        tool = subprocess.Popen([sys.executable, '-c',
            'import pathlib,sys; data=sys.stdin.buffer.read(1); '
            'pathlib.Path(sys.argv[1]).write_text("ran") if data==b"r" else None',
            str(home / 'old-tool-ran')], stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        (home / 'old-tool-pid').write_text(str(tool.pid))
        result = {'state':{'session':{'id':'parent','cwd':str(home.parent),
            'status':{'type':'running','activeTurnId':'turn-parent'}},
            'eventId':11,'turns':[{'id':'turn-parent','status':'in_progress'}],
            'history':[{'id':'spawn-effect','type':'effect','turnId':'turn-parent',
                'title':'agents.spawn','generationStatus':'in_progress',
                'detail':{'toolName':'agents.spawn'},'state':{'status':'running'}}],
            'childSessions':[{'id':'child','status':{'type':'running',
                'activeTurnId':'turn-child'}}]}}
    elif method == 'turn/interrupt':
        # Simulate the pinned Vibe cancellation path: no error frame or reply.
        continue
    elif method in ('session/read', 'session/resume'):
        result = {'state':{'session':{'id':'parent','cwd':str(home.parent),
            'status':{'type':'idle'}},'eventId':20,'turns':[],
            'history':[],'childSessions':[]}}
    elif method == 'session/approvalPolicy/update':
        result = {'runtime':{'activeApprovalPolicy':{'name':
            message['params']['approvalPolicy']}}}
    elif method == 'turn/start':
        result = {'lastEventId':21,'turn':{'id':'reconnected-turn'}}
    else:
        result = {}
    reply(frame, result)
"#;

#[allow(clippy::unwrap_used)] // A malformed disposable server fails at setup, before the Stop assertion.
async fn fixture() -> (Core, PathBuf, u32, vw_rpc::Connection) {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("childstop-fallback-{}", std::process::id()));
    let home = root.join("vibe-home");
    std::fs::create_dir_all(&home).unwrap();
    let program = root.join("server.py");
    std::fs::write(&program, SERVER).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut supervisor = vw_supervisor::SupervisorConfig::new(program, home.clone(), root.clone());
    supervisor.connection.direct_interrupt_timeout = Duration::from_millis(150);
    supervisor.backoff.max_attempts = 2;
    let core = Box::pin(Core::start(
        supervisor,
        Arc::new(vw_supervisor::NoSecret),
        crate::refresh_notice_tests::AlwaysAllow,
        CoreConfig {
            instructions: crate::InstructionsConfig {
                cli_home: Some(root.join("cli")),
            },
            ..CoreConfig::default()
        },
    ))
    .await
    .unwrap();
    let opened = core
        .shared
        .supervisor
        .open_channel(Duration::from_secs(2))
        .await
        .unwrap();
    let state = opened
        .conn
        .request("session/start", json!({}))
        .await
        .unwrap();
    let old_pid = core.shared.supervisor.server_pid().unwrap();
    let key = (opened.generation, opened.conn.channel_id().unwrap());
    drop(
        core.shared
            .store
            .load(state["state"].clone(), vw_session::LoadKind::New)
            .unwrap(),
    );
    let old_conn = opened.conn.clone();
    core.shared
        .channels
        .bind_test_peer("parent", opened.conn, key);
    (core, home, old_pid, old_conn)
}

/// A lost child acknowledgement is bounded by RPC's fatal Stop deadline. The next same-chat
/// Send is submitted in this caller task before the restart monitor can run; it must use the
/// replacement process, and the old tool process must be gone by that replacement's readiness.
#[tokio::test(flavor = "current_thread")]
async fn unresolved_child_spawn_stop_fences_send_and_recovers_after_restart() {
    let (core, home, old_pid, old_conn) = fixture().await;
    let began = Instant::now();
    let error = core
        .execute(
            Origin::Ui,
            Command::InterruptTurn {
                session_id: "parent".into(),
                expected_turn_id: "turn-parent".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ServerUnavailable, "{error:?}");
    assert_eq!(error.message, crate::error::STOP_RESTART_MESSAGE);
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "Stop exceeded its bounded deadline"
    );
    assert!(
        old_conn.death().is_some(),
        "the old transport must be dead before Stop returns"
    );

    // Poll a new Send immediately, without first yielding to the restart monitor.
    let send = core.execute(
        Origin::Ui,
        Command::StartTurn {
            session_id: "parent".into(),
            message: vec![json!({"type":"text","text":"Continue after Stop"})],
            client_user_message_id: None,
        },
    );
    tokio::pin!(send);
    let first = send
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
    assert!(
        first.is_pending(),
        "new Send completed before restart admission: {first:?}"
    );
    let result = tokio::time::timeout(Duration::from_secs(10), send)
        .await
        .expect("chat Send resumed after reconnect");
    assert!(result.is_ok(), "chat Send after reconnect: {result:?}");
    let new_pid = core.shared.supervisor.server_pid().unwrap();
    assert_ne!(
        new_pid, old_pid,
        "the same process answered after a lost Stop reply"
    );
    let calls = std::fs::read_to_string(home.join("calls")).unwrap();
    assert!(
        !calls
            .lines()
            .any(|line| line == format!("{old_pid} turn/start")),
        "the new Send reached the old runtime: {calls}"
    );
    assert!(
        calls
            .lines()
            .any(|line| line == format!("{new_pid} turn/start")),
        "the replacement did not receive the Send: {calls}"
    );

    let child_pid: u32 = std::fs::read_to_string(home.join("old-tool-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let child_status = std::fs::read_to_string(format!("/proc/{child_pid}/stat")).ok();
    assert!(
        child_status.as_deref().is_none_or(|status| {
            status
                .rsplit_once(") ")
                .is_some_and(|(_, rest)| rest.starts_with('Z') || rest.starts_with('X'))
        }),
        "old child tool is still runnable: {child_status:?}"
    );
    assert!(
        !home.join("old-tool-ran").exists(),
        "old child tool ran after Stop"
    );
    core.shutdown().await;
}
