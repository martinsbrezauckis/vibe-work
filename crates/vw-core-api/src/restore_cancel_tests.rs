//! Cancellation at the real resume/restore boundary over a deterministic stdio mux peer.
//! Uses the supervisor, channel registry and gate; no browser, model or provider login is used.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::{Command, CommandResult, Core, CoreConfig, ErrorCode, Origin};

/// How long a test waits for an event of its fixture: a marker the fixture server touches, a transport that closes, a
/// restart that settles, a send that recovers. The fixture is a real child process and the supervisor respawns real
/// processes, so how long such an event takes depends on the machine's load. A wait ends when its event happens; only
/// a hang reaches this bound. The windows in which something must NOT happen (500 ms, 300 ms, 2 s checks) are not
/// events and stay short.
pub(super) const WAIT_FOR_EVENT: Duration = Duration::from_secs(120);

const SERVER: &str = r"#!/usr/bin/env python3
import json, os, pathlib, sys, threading, time
home = pathlib.Path(os.environ['VIBE_HOME'])
output = threading.Lock()
def emit(frame):
    with output:
        print(json.dumps(frame), flush=True)
def answer(frame, message, result):
    frame = dict(frame)
    frame['message'] = {'jsonrpc':'2.0', 'id':message['id'], 'result':result}
    emit(frame)
def held(frame, message, result, marker):
    (home / marker).touch()
    release = 'release-lease' if marker == 'lease-held' else 'release'
    while not (home / release).exists():
        time.sleep(.005)
    answer(frame, message, result)
def end_own_lease(frame):
    while not (home / 'end-own-lease').exists():
        time.sleep(.005)
    (home / 'own-lease').unlink()
    update = dict(frame)
    update['message'] = {'jsonrpc':'2.0', 'method':'session/lease/updated',
        'params':{'sessionId':'chat', 'leaseHolder':None}}
    emit(update)
for line in sys.stdin:
    frame = json.loads(line)
    message = frame['message']
    if message is None:
        emit(frame)
        continue
    if 'id' not in message:
        continue
    method = message['method']
    params = message.get('params', {})
    sid = params.get('sessionId', 'chat')
    with (home / 'calls').open('a') as log:
        log.write(json.dumps(message) + '\n')
    if method == 'initialize':
        result = {'serverInfo':{'name':'restore-cancel-test','version':'0'}}
    elif method == 'session/list':
        result = {'items':[], 'nextCursor':None}
    elif method == 'session/history/clear':
        result = {'state':{'session':{'id':'fresh','cwd':str(home.parent),
            'status':{'type':'idle'}},'turns':[], 'history':[], 'eventId':0}}
    elif method == 'session/lease/subscribe':
        rows = []
        if (home / 'own-lease').exists():
            rows.append({'sessionId':'chat', 'leaseHolder':{'processId':os.getpid()}})
            threading.Thread(target=end_own_lease, args=(frame,), daemon=True).start()
        result = {'held':rows}
    elif method in ('session/read', 'session/resume'):
        if method == 'session/resume' and sid == 'import':
            sid = 'imported'
        result = {'state':{'session':{'id':sid,'cwd':str(home.parent),
            'status':{'type':'idle'}},'turns':[], 'history':[], 'eventId':0}}
    elif method == 'session/approvalPolicy/update':
        result = {'runtime':{'activeApprovalPolicy':{'name':params['approvalPolicy']}}}
        if (home / 'update-result.json').exists():
            result = json.loads((home / 'update-result.json').read_text())
    elif method == 'loops/list':
        result = {'loops':[]}
    elif method == 'config/read':
        result = {'config':{'models':[]}}
    else:
        result = {}
    marker = None
    if method == 'session/approvalPolicy/update' and sid != 'second':
        marker = 'approval-held'
    if method == 'session/read' and (home / 'hold-read').exists():
        marker = 'read-held'
    if method == 'session/lease/subscribe' and (home / 'hold-lease').exists():
        marker = 'lease-held'
    if method == 'initialize' and (home / 'hold-restart').exists():
        marker = 'restart-held'
    if method == 'plugin_catalog/read' and (home / 'reject-catalog').exists():
        frame = dict(frame)
        frame['message'] = {'jsonrpc':'2.0','id':message['id'],
            'error':{'code':-32000,'message':'test: catalog read refused'}}
        emit(frame)
    elif marker and not (home / ('release-lease' if marker == 'lease-held' else 'release')).exists():
        threading.Thread(target=held,args=(frame,message,result,marker),daemon=True).start()
    else:
        answer(frame,message,result)
";

pub(super) struct Rig {
    pub(super) core: Arc<Core>,
    root: PathBuf,
    pub(super) home: PathBuf,
}

// Fixture setup failures must fail the test at the point where the fixture is prepared.
#[allow(clippy::unwrap_used)]
impl Rig {
    pub(super) async fn new(name: &str) -> Self {
        Self::new_with_backoff(name, None).await
    }

    pub(super) async fn new_with_backoff(name: &str, restart_delay: Option<Duration>) -> Self {
        Self::new_with_marker(name, restart_delay, None).await
    }

    /// `marker` names a file created in the server's home before it starts.
    async fn new_with_marker(
        name: &str,
        restart_delay: Option<Duration>,
        marker: Option<&str>,
    ) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("vw-restore-cancel-{name}-{}", std::process::id()));
        let home = root.join("vibe");
        std::fs::create_dir_all(&home).unwrap();
        if let Some(marker) = marker {
            std::fs::write(home.join(marker), "").unwrap();
        }
        let program = root.join("server.py");
        std::fs::write(&program, SERVER).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut supervisor =
            vw_supervisor::SupervisorConfig::new(program, home.clone(), root.clone());
        if let Some(delay) = restart_delay {
            supervisor.backoff.initial = delay;
            supervisor.backoff.max = delay;
        }
        let core = Box::pin(Core::start(
            supervisor,
            Arc::new(vw_supervisor::NoSecret),
            crate::refresh_notice_tests::AlwaysAllow,
            CoreConfig {
                reopen_timeout: Duration::from_secs(2),
                instructions: crate::InstructionsConfig {
                    cli_home: Some(root.join("cli")),
                },
                ..CoreConfig::default()
            },
        ))
        .await
        .unwrap();
        Self {
            core: Arc::new(core),
            root,
            home,
        }
    }

    pub(super) async fn reached(&self, marker: &str) {
        tokio::time::timeout(WAIT_FOR_EVENT, async {
            while !self.home.join(marker).exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the fixture server never reached {marker}"));
    }

    pub(super) fn release(&self) {
        std::fs::write(self.home.join("release"), "").unwrap();
    }

    pub(super) fn resume_calls(&self, id: &str) -> usize {
        std::fs::read_to_string(self.home.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|call| call["method"] == "session/resume" && call["params"]["sessionId"] == id)
            .count()
    }

    async fn send(&self, id: &str) -> Result<vw_gate::Reply, crate::CoreError> {
        self.core
            .forward(
                Origin::Ui,
                "turn/start",
                json!({
                    "sessionId":id, "message":[{"type":"text","text":"Continue"}]
                }),
                None,
            )
            .await
    }

    pub(super) async fn finish(self) {
        self.release();
        self.core.shutdown().await;
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

#[path = "restore_loop_tests.rs"]
mod loop_tests;
#[path = "restore_reopen_order_tests.rs"]
mod reopen_order;

#[tokio::test]
async fn bounded_open_removes_the_unverified_resumed_channel() {
    let rig = Rig::new("timeout").await;
    let core = rig.core.clone();
    let opening = tokio::spawn(async move {
        core.bounded_open("chat", core.attach_session(Origin::Ui, "chat"))
            .await
    });
    rig.reached("approval-held").await;
    let key = rig.core.shared.channels.key_of("chat").unwrap();
    assert!(rig.core.shared.channels.is_restoring("chat"));
    assert_eq!(
        opening.await.unwrap().unwrap_err().code,
        ErrorCode::SessionStuck
    );
    assert_eq!(
        rig.core.shared.channels.key_of("chat"),
        None,
        "unverified slot survived timeout"
    );
    assert!(!rig.core.shared.channels.has_channel("chat"));
    assert_eq!(
        rig.send("chat").await.unwrap_err().code,
        ErrorCode::SessionStuck
    );
    rig.release();
    rig.core.retry_reopen(Origin::Ui, "chat").await.unwrap();
    rig.send("chat").await.unwrap();
    assert_ne!(rig.core.shared.channels.key_of("chat"), Some(key));
    assert!(rig.core.shared.channels.has_channel("chat"));
    rig.finish().await;
}

#[tokio::test]
async fn abort_removes_only_its_channel_and_a_second_chat_keeps_working() {
    for mode in ["accept-edits", "auto-approve"] {
        let rig = Rig::new(&format!("abort-{mode}")).await;
        rig.core
            .shared
            .access
            .observe_runtime("chat", &json!({"activeApprovalPolicy":{"name":mode}}));
        let core = rig.core.clone();
        let opening = tokio::spawn(async move { core.attach_session(Origin::Ui, "chat").await });
        rig.reached("approval-held").await;
        rig.core.attach_session(Origin::Ui, "second").await.unwrap();
        assert!(rig.core.shared.channels.has_channel("second"));
        let second_key = rig.core.shared.channels.key_of("second").unwrap();
        let second_conn = rig.core.shared.channels.bound("second").unwrap();
        std::fs::write(rig.home.join("hold-restart"), "").unwrap();
        opening.abort();
        assert!(opening.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(8), second_conn.closed())
            .await
            .expect("a shared process failure must fail the other chat promptly");
        rig.reached("restart-held").await;
        // The mux announces process death to every channel before its stdout closes
        // (mux.rs), while a failed interrupt-before-close kills the process (close.rs).
        // Preserve the second chat's binding until the new generation inventories it.
        assert_eq!(
            rig.core.shared.channels.key_of("chat"),
            None,
            "unverified slot survived abort in {mode}"
        );
        assert_eq!(rig.core.shared.channels.lost(second_key), None);
        assert_eq!(
            rig.core.shared.channels.session_of(second_key).as_deref(),
            Some("second"),
            "a shared process failure must preserve the second chat for restart"
        );
        rig.release();
        tokio::time::timeout(WAIT_FOR_EVENT, rig.send("second"))
            .await
            .expect("the second chat must recover after the process is replaced")
            .unwrap();
        assert!(rig.core.shared.channels.has_channel("second"));
        assert!(rig.core.shared.channels.key_of("second").unwrap().0 > second_key.0);
        rig.send("chat").await.unwrap();
        assert!(rig.core.shared.channels.has_channel("chat"));
        assert_eq!(
            rig.core.shared.access.remembered("chat").as_deref(),
            Some(mode)
        );
        let calls: Vec<serde_json::Value> = std::fs::read_to_string(rig.home.join("calls"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .filter(|call: &serde_json::Value| call["params"]["sessionId"] == "chat")
            .collect();
        let methods: Vec<_> = calls
            .iter()
            .filter_map(|call| call["method"].as_str())
            .collect();
        assert_eq!(
            methods
                .iter()
                .filter(|method| **method == "session/resume")
                .count(),
            2
        );
        let verified = methods
            .iter()
            .rposition(|method| *method == "session/approvalPolicy/update")
            .unwrap();
        let sent = methods
            .iter()
            .position(|method| *method == "turn/start")
            .unwrap();
        assert!(
            verified < sent,
            "the new send must follow a fresh verified restore: {methods:?}"
        );
        rig.finish().await;
    }
}

#[tokio::test]
async fn cancellation_does_not_close_a_later_replacement() {
    let rig = Rig::new("replacement").await;
    let core = rig.core.clone();
    let opening = tokio::spawn(async move { core.attach_session(Origin::Ui, "chat").await });
    rig.reached("approval-held").await;
    let cancelled = rig.core.shared.channels.bound("chat").unwrap();
    let generation = rig.core.shared.channels.key_of("chat").unwrap().0;
    let methods = Arc::default();
    let peer = crate::refresh_notice_tests::attach_mock_channel_from(
        &rig.core, "chat", generation, 900, methods,
    );
    opening.abort();
    assert!(opening.await.unwrap_err().is_cancelled());
    assert_eq!(
        rig.core.shared.channels.key_of("chat"),
        Some((generation, 900))
    );
    rig.core
        .shared
        .channels
        .request("loops/list", json!({"sessionId":"chat"}))
        .await
        .unwrap();
    tokio::time::timeout(WAIT_FOR_EVENT, cancelled.closed())
        .await
        .expect("the cancelled transport must close even after its slot was replaced");
    rig.finish().await;
    peer.abort();
}

#[tokio::test]
async fn old_ask_chat_reopens_in_accept_edits_without_a_security_alert() {
    let rig = Rig::new("old-ask-silent").await;
    rig.core
        .shared
        .access
        .observe_runtime("chat", &json!({"activeApprovalPolicy":{"name":"ask"}}));
    let mut events = rig.core.shared.events.subscribe();
    rig.release();
    rig.core.attach_session(Origin::Ui, "chat").await.unwrap();
    let calls = std::fs::read_to_string(rig.home.join("calls")).unwrap();
    let switch = calls
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|call| call["method"] == "session/approvalPolicy/update")
        .unwrap();
    assert_eq!(switch["params"]["approvalPolicy"], "accept-edits");
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(
                event,
                crate::CoreEvent::Alert {
                    kind: crate::AlertKind::AccessModeLowered,
                    ..
                }
            ),
            "old Ask created a security alert"
        );
    }
    rig.finish().await;
}

#[tokio::test]
async fn abort_while_reading_the_profile_does_not_strand_the_restore_mark() {
    let rig = Rig::new("read-abort").await;
    std::fs::write(rig.home.join("hold-read"), "").unwrap();
    let core = rig.core.clone();
    let reading = tokio::spawn(async move { core.begin_restore("chat", None).await });
    rig.reached("read-held").await;
    reading.abort();
    assert!(reading.await.is_err());
    assert!(!rig.core.shared.channels.is_restoring("chat"));
    rig.finish().await;
}

#[tokio::test]
async fn abort_removes_an_imported_channel_under_its_actual_id() {
    let rig = Rig::new("import").await;
    let core = rig.core.clone();
    let opening = tokio::spawn(async move { core.attach_session(Origin::Ui, "import").await });
    rig.reached("approval-held").await;
    assert!(rig.core.shared.channels.key_of("imported").is_some());
    opening.abort();
    assert!(opening.await.unwrap_err().is_cancelled());
    assert_eq!(rig.core.shared.channels.key_of("imported"), None);
    rig.finish().await;
}

#[tokio::test]
async fn an_imported_binding_is_hidden_before_observation_and_removed_synchronously() {
    let rig = Rig::new("import-before-observe").await;
    let restore = rig.core.begin_restore("import", None).await;
    let (params, token) = restore.resume_request(false).unwrap();
    rig.core
        .shared
        .gate
        .call("session/resume", params, token.as_ref())
        .await
        .unwrap();
    assert!(rig.core.shared.channels.key_of("imported").is_some());
    assert!(
        !rig.core.shared.channels.has_channel("imported"),
        "import was exposed before verification"
    );
    drop(restore);
    assert_eq!(
        rig.core.shared.channels.key_of("imported"),
        None,
        "detachment must not wait for a spawned task"
    );
    rig.finish().await;
}

#[tokio::test]
async fn abort_of_a_forced_resume_invalidates_the_exact_preexisting_channel() {
    let rig = Rig::new("forced-abort").await;
    rig.release();
    rig.core.attach_session(Origin::Ui, "chat").await.unwrap();
    let key = rig.core.shared.channels.key_of("chat").unwrap();
    std::fs::remove_file(rig.home.join("release")).unwrap();
    let core = rig.core.clone();
    let opening = tokio::spawn(async move {
        core.open_session(Origin::Ui, "chat", Duration::from_secs(20))
            .await
    });
    rig.reached("approval-held").await;
    assert_eq!(rig.core.shared.channels.key_of("chat"), Some(key));
    opening.abort();
    assert!(opening.await.unwrap_err().is_cancelled());
    assert_eq!(rig.core.shared.channels.key_of("chat"), None);
    rig.finish().await;
}

#[tokio::test]
async fn abort_before_resume_preserves_an_existing_verified_channel() {
    let rig = Rig::new("attached-read-abort").await;
    rig.release();
    rig.core.attach_session(Origin::Ui, "chat").await.unwrap();
    let key = rig.core.shared.channels.key_of("chat").unwrap();
    std::fs::remove_file(rig.home.join("release")).unwrap();
    std::fs::write(rig.home.join("hold-read"), "").unwrap();
    let core = rig.core.clone();
    let reading = tokio::spawn(async move { core.begin_restore("chat", None).await });
    rig.reached("read-held").await;
    reading.abort();
    assert!(reading.await.is_err());
    assert_eq!(rig.core.shared.channels.key_of("chat"), Some(key));
    assert!(rig.core.shared.channels.has_channel("chat"));
    rig.finish().await;
}

#[tokio::test]
async fn wrong_empty_or_missing_verification_refuses_visibly() {
    for (name, result) in [
        (
            "wrong",
            json!({"runtime":{"activeApprovalPolicy":{"name":"auto-approve"}}}),
        ),
        (
            "empty",
            json!({"runtime":{"activeApprovalPolicy":{"name":""}}}),
        ),
        ("missing", json!({})),
    ] {
        let rig = Rig::new(name).await;
        rig.release();
        std::fs::write(rig.home.join("update-result.json"), result.to_string()).unwrap();
        let error = rig
            .core
            .attach_session(Origin::Ui, "chat")
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::AccessModeUnverified);
        assert!(error.message.contains("Nothing was sent"));
        assert_eq!(rig.core.shared.channels.key_of("chat"), None);
        rig.finish().await;
    }
}

#[path = "restore_retry_tail_tests.rs"]
mod retry_tail;
