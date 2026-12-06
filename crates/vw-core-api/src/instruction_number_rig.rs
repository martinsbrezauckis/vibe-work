//! A deterministic multiplexed Vibe stand-in for the saved-instruction number tests.
//! The server keeps no chat state of its own: every chat answers from its id (a `used` chat has a finished turn, a
//! `fresh` one none, `busy`, `proc` and `paused` ones are working, run a background process or hold a paused queue).
//! Control is by marker files in its home: `hold-<method>` keeps every answer to that method until
//! `release-<method>` exists and `held-<method>` says that one arrived, so a test waits on the event instead of on a
//! timer. `<method>` is the request name with `/` written as `-`. The call log names each request.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::instructions_view::{InstructionsRequest, InstructionsScope};
use crate::{Core, CoreConfig, CoreError, Origin};

const SERVER: &str = r"#!/usr/bin/env python3
import json, os, pathlib, sys, threading, time
home = pathlib.Path(os.environ['VIBE_HOME'])
output = threading.Lock()
counters = {'start': 0, 'event': 0}
def emit(frame):
    with output:
        print(json.dumps(frame), flush=True)
def reply(frame, message, payload):
    frame = dict(frame)
    frame['message'] = dict({'jsonrpc':'2.0', 'id':message['id']}, **payload)
    emit(frame)
    if message['method'] == 'session/stop' and 'result' in payload:
        # Vibe closes the channel of a chat it stopped, right after answering.
        emit({'channelId':frame['channelId'], 'message':None})
def held(slug, frame, message, payload):
    (home / ('held-' + slug)).touch()
    while not (home / ('release-' + slug)).exists():
        time.sleep(.002)
    reply(frame, message, payload)
def chat(sid):
    counters['event'] += 1
    cwd = home.parent
    if (home / ('cwd-' + sid)).exists():
        cwd = pathlib.Path((home / ('cwd-' + sid)).read_text().strip())
    state = {'session':{'id':sid, 'cwd':str(cwd), 'status':{'type':'idle'}},
        'turns':[{'id':'t0', 'status':'completed'}], 'history':[], 'eventId':counters['event']}
    if sid.startswith('fresh') or sid.startswith('new') or (home / ('empty-turns-' + sid)).exists():
        state['turns'] = []
    if sid.startswith('used-fork-of-'):
        state['session']['parentSessionId'] = sid[len('used-fork-of-'):]
    if (home / ('owns-' + sid)).exists():
        state['childSessions'] = [{'id':'used-fork-of-' + sid}]
    if 'proc' in sid:
        state['backgroundProcesses'] = [{'id':'p1', 'status':'running'}]
    if not (home / ('queue-empty-' + sid)).exists():
        if 'paused' in sid:
            state['turnQueue'] = {'items':[{'id':'q1'}], 'paused':True}
        if 'queued' in sid:
            state['turnQueue'] = {'items':[{'id':'q1'}], 'paused':False}
    return state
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
    sid = params.get('sessionId') or params.get('sourceSessionId') or ''
    slug = method.replace('/', '-')
    with (home / 'calls').open('a') as log:
        log.write(json.dumps({'method':method, 'sid':sid, 'params':params}) + '\n')
    payload = {'result':{}}
    if (home / ('reject-' + slug)).exists():
        payload = {'error':{'code':-32000, 'message':'test: refused ' + method}}
    elif method == 'initialize':
        payload = {'result':{'serverInfo':{'name':'instruction-number-test', 'version':'0'}}}
    elif method == 'session/list':
        payload = {'result':{'items':[], 'nextCursor':None}}
    elif method == 'session/lease/subscribe':
        # `lease-own-<chat>` makes the inventory show this very server as the holder of the chat.
        rows = [{'sessionId':name[len('lease-own-'):], 'leaseHolder':{'processId':os.getpid()}}
            for name in os.listdir(home) if name.startswith('lease-own-')]
        payload = {'result':{'held':rows}}
    elif method == 'session/start':
        counters['start'] += 1
        payload = {'result':{'state':chat('new%d' % counters['start'])}}
    elif method == 'session/continue':
        payload = {'result':{'state':chat('used-continued')}}
    elif method == 'session/fork':
        payload = {'result':{'state':chat('used-fork-of-' + sid)}}
    elif method in ('session/read', 'session/resume', 'session/compact'):
        if method == 'session/resume' and sid == 'import':
            sid = 'used-imported'
        payload = {'result':{'state':chat(sid)}}
    elif method == 'session/approvalPolicy/update':
        payload = {'result':{'runtime':{'activeApprovalPolicy':{'name':params['approvalPolicy']}}}}
    elif method == 'session/stop':
        payload = {'result':{'closed': not (home / 'stop-open').exists()}}
    elif method == 'loops/list':
        payload = {'result':{'loops':[{'id':'loop1', 'prompt':'scheduled work'}] if (home / ('loops-' + sid)).exists() else []}}
    elif method == 'config/read':
        payload = {'result':{'config':{'models':[]}}}
    elif method == 'turn/start' and (home / 'conflict-once').exists() and not (home / 'conflict-done').exists():
        (home / 'conflict-done').touch()
        payload = {'error':{'code':'conflict', 'message':'conflict', 'data':{'harnessCode':'turn_conflict', 'details':{'active_turn_id':'t0'}}}}
    if (home / ('hold-' + slug)).exists() and not (home / ('release-' + slug)).exists():
        threading.Thread(target=held, args=(slug, frame, message, payload), daemon=True).start()
    else:
        reply(frame, message, payload)
";

/// One request of the call log.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Call {
    pub(super) method: String,
    pub(super) sid: String,
}

pub(super) struct Rig {
    pub(super) core: Arc<Core>,
    pub(super) root: PathBuf,
    pub(super) home: PathBuf,
    saves: AtomicUsize,
}

fn slug(method: &str) -> String {
    method.replace('/', "-")
}

/// Valid params of every method that sends work, for chat `id`.
pub(super) fn params(method: &str, id: &str) -> Value {
    let message = json!([{"type":"text","text":"Continue"}]);
    match method {
        "turn/start" => json!({"sessionId":id, "message":message}),
        "session/turn/enqueue" => json!({
            "sessionId":id,
            "entries":[{"role":"user", "content":[{"type":"text", "text":"Continue"}]}]
        }),
        "turn/retry" => json!({"sessionId":id, "expectedTurnId":"t0"}),
        "turn/steer" => json!({"sessionId":id, "expectedTurnId":"t0", "message":message}),
        "session/turn/queue/replace" => json!({
            "sessionId":id,
            "queueItemId":"q1",
            "entries":[{"role":"user", "content":[{"type":"text", "text":"Continue"}]}]
        }),
        "session/shellCommand" => json!({"sessionId":id, "command":"pwd"}),
        "session/context/inject" => json!({"sessionId":id, "input":[{"type":"text", "text":"hi"}]}),
        "loops/create" => json!({"sessionId":id, "interval":"1h", "prompt":"again"}),
        "loops/run" => json!({"sessionId":id, "loopId":"loop1"}),
        _ => json!({"sessionId":id}),
    }
}

// Fixture setup failures must fail the test at the point where the fixture is prepared.
#[allow(clippy::unwrap_used)]
impl Rig {
    pub(super) async fn new(name: &str) -> Self {
        Self::with_managed_hooks(name, None).await
    }

    pub(super) async fn with_managed_hooks(name: &str, managed_hooks: Option<&str>) -> Self {
        Self::with_setup(name, managed_hooks, |_| {}).await
    }

    pub(super) async fn with_setup(
        name: &str,
        managed_hooks: Option<&str>,
        setup: impl FnOnce(&Path),
    ) -> Self {
        use std::os::unix::fs::PermissionsExt;
        // Project fixtures must name their real folder even when TMPDIR passes through a symlink.
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let root = temp.join(format!(
            "vw-instruction-number-{name}-{}",
            std::process::id()
        ));
        let home = root.join("vibe");
        std::fs::create_dir_all(&home).unwrap();
        let program = root.join("server.py");
        std::fs::write(&program, SERVER).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut supervisor =
            vw_supervisor::SupervisorConfig::new(program, home.clone(), root.clone());
        if name == "outbound-permit" {
            supervisor.connection.channel_max_in_flight = 1;
        }
        if let Some(text) = managed_hooks {
            supervisor
                .extra_env
                .push(("VW_MANAGED_HOOKS".into(), text.into()));
        }
        setup(&root);
        let core = Box::pin(Core::start(
            supervisor,
            Arc::new(vw_supervisor::NoSecret),
            crate::refresh_notice_tests::AlwaysAllow,
            CoreConfig {
                projects_dir: Some(root.join("projects")),
                reopen_timeout: Duration::from_secs(2),
                instructions: crate::InstructionsConfig {
                    cli_home: Some(root.join("cli")),
                },
                ..CoreConfig::default()
            },
        ))
        .await
        .unwrap();
        core.register_picked_folder(&root).unwrap();
        Self {
            core: Arc::new(core),
            root,
            home,
            saves: AtomicUsize::new(0),
        }
    }

    /// Keeps every answer to `method` until [`Self::release`].
    pub(super) fn hold(&self, method: &str) {
        std::fs::write(self.home.join(format!("hold-{}", slug(method))), "").unwrap();
    }

    /// Waits until one request of `method` is held.
    pub(super) async fn reached(&self, method: &str) {
        let marker = self.home.join(format!("held-{}", slug(method)));
        tokio::time::timeout(Duration::from_secs(20), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {method} request was held"));
    }

    pub(super) fn release(&self, method: &str) {
        std::fs::write(self.home.join(format!("release-{}", slug(method))), "").unwrap();
    }

    /// Makes the server refuse `method`, or (with `stop-open`) answer a stop with `closed: false`.
    pub(super) fn flag(&self, name: &str) {
        std::fs::write(self.home.join(name), "").unwrap();
    }

    pub(super) fn unflag(&self, name: &str) {
        let _ = std::fs::remove_file(self.home.join(name));
    }

    pub(super) fn calls(&self) -> Vec<Call> {
        std::fs::read_to_string(self.home.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .map(|call| Call {
                method: call["method"].as_str().unwrap_or_default().to_owned(),
                sid: call["sid"].as_str().unwrap_or_default().to_owned(),
            })
            .collect()
    }

    /// `count` must be `n`; the failure shows the whole call log of the chat.
    pub(super) fn expect_count(&self, method: &str, sid: &str, n: usize) {
        assert_eq!(
            self.count(method, sid),
            n,
            "{method} requests for {sid}: {:?}",
            self.methods(sid)
        );
    }

    pub(super) fn count(&self, method: &str, sid: &str) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.method == method && call.sid == sid)
            .count()
    }

    /// The methods sent for `sid`, in order.
    pub(super) fn methods(&self, sid: &str) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| call.sid == sid)
            .map(|call| call.method)
            .collect()
    }

    /// Saves personal instructions (a file change and nothing else: no Apply).
    pub(super) async fn save(&self) {
        let n = self.saves.fetch_add(1, Ordering::SeqCst);
        let expected = (n > 0).then(|| format!("saved text {}", n - 1));
        self.core
            .instructions(
                Origin::Ui,
                InstructionsRequest::Write {
                    scope: InstructionsScope::Personal,
                    text: format!("saved text {n}"),
                    expected,
                },
            )
            .await
            .unwrap();
    }

    /// Saves, then applies, the way the settings screen does.
    pub(super) async fn save_and_apply(&self) -> Result<crate::CommandResult, CoreError> {
        self.save().await;
        self.core
            .instructions(
                Origin::Ui,
                InstructionsRequest::Apply {
                    scope: InstructionsScope::Personal,
                },
            )
            .await
    }

    /// The open, with its result.
    pub(super) async fn attach_result(&self, id: &str) -> Result<(), CoreError> {
        self.core.attach_session(Origin::Ui, id).await
    }

    /// Opens the chat. A chat whose id says `busy` is working from then on, the way a live turn would show.
    pub(super) async fn attach(&self, id: &str) {
        self.core.attach_session(Origin::Ui, id).await.unwrap();
        if id.contains("busy") {
            self.set_state(
                id,
                &json!({"status":{"type":"running", "activeTurnId":"t0"}}),
                true,
            );
        }
    }

    /// Replaces the store's state of the chat: a used chat with `session` fields merged in, and its turn unfinished
    /// when `running`. `session.cwd: null` leaves the folder unknown.
    pub(super) fn set_state(&self, id: &str, session: &Value, running: bool) {
        // The folder the stand-in server reports for the chat (`cwd-<id>`), else the main folder of the rig.
        let cwd = std::fs::read_to_string(self.home.join(format!("cwd-{id}"))).map_or_else(
            |_| self.root.to_string_lossy().into_owned(),
            |text| text.trim().to_owned(),
        );
        let mut state = json!({
            "session":{"id":id, "cwd":cwd, "status":{"type":"idle"}},
            "turns":[{"id":"t0", "status":if running { "in_progress" } else { "completed" }}],
            "history":[], "eventId":1_000_000});
        for (key, value) in session.as_object().unwrap() {
            if value.is_null() {
                state["session"].as_object_mut().unwrap().remove(key);
            } else {
                state["session"][key] = value.clone();
            }
        }
        let _ = self
            .core
            .shared
            .store
            .load(state, vw_session::LoadKind::Replace)
            .unwrap();
    }

    /// A chat's new message through the dispatcher.
    pub(super) async fn send(&self, id: &str) -> Result<vw_gate::Reply, CoreError> {
        self.send_with("turn/start", id).await
    }

    pub(super) async fn send_with(
        &self,
        method: &str,
        id: &str,
    ) -> Result<vw_gate::Reply, CoreError> {
        self.core
            .forward(Origin::Ui, method, params(method, id), None)
            .await
    }

    /// The same send, running while the test waits on the server.
    pub(super) fn send_task(
        &self,
        method: &str,
        id: &str,
    ) -> tokio::task::JoinHandle<Result<vw_gate::Reply, CoreError>> {
        let core = Arc::clone(&self.core);
        let (method, params) = (method.to_owned(), params(method, id));
        tokio::spawn(async move { core.forward(Origin::Ui, &method, params, None).await })
    }

    pub(super) async fn finish(self) {
        for marker in std::fs::read_dir(&self.home).unwrap().flatten() {
            if let Some(name) = marker
                .file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("hold-"))
            {
                let _ = std::fs::write(self.home.join(format!("release-{name}")), "");
            }
        }
        self.core.shutdown().await;
        std::fs::remove_dir_all(self.root).unwrap();
    }
}
