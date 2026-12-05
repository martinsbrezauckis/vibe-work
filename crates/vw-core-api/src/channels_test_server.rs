//! A fake Vibe over stdio for the registry's tests: it answers every request, logs requests and channel closes, and
//! holds one request on a barrier when told to. Uses the supervisor, the registry and the gate; no browser, model
//! or provider login. Used by `channels_admit_tests` and `steer_stale_tests`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::{Core, CoreConfig};

/// Answers every request, logs requests and closes per channel. While `hold-open` exists, the next new channel's
/// `initialize` waits for `release`; while `hold-lease` exists, the next `session/lease/subscribe` waits for
/// `release-lease`. A held request writes its channel id into `open-held` / `lease-held` first, so a test knows the
/// server holds it.
pub(crate) const SERVER: &str = r"#!/usr/bin/env python3
import json, os, pathlib, sys, threading, time
home = pathlib.Path(os.environ['VIBE_HOME'])
output = threading.Lock()
attached = {}
def emit(frame):
    with output:
        print(json.dumps(frame), flush=True)
def log(name, value):
    with (home / name).open('a') as out:
        out.write(json.dumps(value) + '\n')
def state(sid):
    turns = [{'id':'old-turn','status':'interrupted'}] if (home / 'old-turn').exists() else []
    if (home / 'completed-turn').exists():
        turns = [{'id':'old-turn','status':'completed'}]
    return {'state':{'session':{'id':sid,'cwd':str(home.parent),'status':{'type':'idle'}},
        'turns':turns, 'history':[], 'eventId':0}}
def answer(frame, message, result):
    frame = dict(frame)
    frame['message'] = {'jsonrpc':'2.0', 'id':message['id'], 'result':result}
    emit(frame)
def held(frame, message, result, marker, release):
    (home / marker).write_text(str(frame.get('channelId')))
    while not (home / release).exists():
        time.sleep(.005)
    answer(frame, message, result)
for line in sys.stdin:
    frame = json.loads(line)
    message = frame['message']
    if message is None:
        attached.pop(frame.get('channelId'), None)
        log('closes', {'channel': str(frame.get('channelId'))})
        emit(frame)
        continue
    if 'id' not in message:
        continue
    method = message['method']
    params = message.get('params', {})
    sid = params.get('sessionId', 'chat')
    log('calls', {'channel': str(frame.get('channelId')), 'method': method,
        'sessionId': params.get('sessionId')})
    if method == 'initialize':
        result = {'serverInfo':{'name':'resume-admit-test','version':'0'}}
        if (home / 'hold-open').exists() and not (home / 'release').exists():
            threading.Thread(target=held, args=(frame, message, result, 'open-held', 'release'),
                daemon=True).start()
            continue
    elif method in ('session/start', 'session/continue'):
        result = state('started')
        attached[frame.get('channelId')] = 'started'
    elif method in ('session/read', 'session/resume'):
        if method == 'session/read' and (home / 'unknown-read-fails').exists() and sid not in ('chat', 'started', 'imported'):
            frame = dict(frame)
            frame['message'] = {'jsonrpc':'2.0', 'id':message['id'],
                'error':{'code':'not_found', 'message':'Session not found: ' + str(sid)}}
            emit(frame)
            continue
        result = state(sid)
        if method == 'session/resume':
            attached[frame.get('channelId')] = sid
    elif method in ('plugin/info', 'plugin/reload') and (home / 'strict-plugin-channel').exists():
        if attached.get(frame.get('channelId')) != sid:
            frame = dict(frame)
            frame['message'] = {'jsonrpc':'2.0', 'id':message['id'],
                'error':{'code':'conflict', 'message':'Start, resume, or continue a session before using this method'}}
            emit(frame)
            continue
        result = {'info': {'components': []}} if method == 'plugin/info' else {}
    elif method == 'session/list':
        result = {'items':[], 'nextCursor':None}
    elif method == 'session/lease/subscribe':
        result = {'held':[]}
        if (home / 'hold-lease').exists() and not (home / 'release-lease').exists():
            threading.Thread(target=held, args=(frame, message, result, 'lease-held', 'release-lease'),
                daemon=True).start()
            continue
    elif method == 'session/approvalPolicy/update':
        result = {'runtime':{'activeApprovalPolicy':{'name':params['approvalPolicy']}}}
    elif method == 'loops/list':
        result = {'loops':[]}
    elif method == 'config/read':
        result = {'config':{'models':[]}}
    else:
        result = {}
    answer(frame, message, result)
";

pub(crate) struct Rig {
    pub(crate) core: Arc<Core>,
    pub(crate) root: PathBuf,
    home: PathBuf,
}

// Fail where a fixture operation fails, rather than continuing with an incomplete fixture.
fn fixture<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|error| panic!("fixture operation failed: {error:?}"))
}

impl Rig {
    pub(crate) async fn new(name: &str) -> Self {
        Self::with_secrets(name, Arc::new(vw_supervisor::NoSecret)).await
    }

    pub(crate) fn require_plugin_channel(&self) {
        fixture(std::fs::write(self.home.join("strict-plugin-channel"), ""));
    }

    pub(crate) fn completed_turn(&self) {
        fixture(std::fs::write(self.home.join("completed-turn"), ""));
    }

    pub(crate) async fn with_secrets(
        name: &str,
        secrets: Arc<dyn vw_supervisor::SecretProvider>,
    ) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("vw-test-server-{name}-{}", std::process::id()));
        let home = root.join("vibe");
        fixture(std::fs::create_dir_all(&home));
        let program = root.join("server.py");
        fixture(std::fs::write(&program, SERVER));
        fixture(std::fs::set_permissions(
            &program,
            std::fs::Permissions::from_mode(0o700),
        ));
        let supervisor = vw_supervisor::SupervisorConfig::new(program, home.clone(), root.clone());
        let core = fixture(
            Box::pin(Core::start(
                supervisor,
                secrets,
                crate::refresh_notice_tests::AlwaysAllow,
                CoreConfig {
                    reopen_timeout: Duration::from_secs(20),
                    instructions: crate::InstructionsConfig {
                        cli_home: Some(root.join("cli")),
                    },
                    ..CoreConfig::default()
                },
            ))
            .await,
        );
        Self {
            core: Arc::new(core),
            root,
            home,
        }
    }

    /// The project's config, written the way another program would.
    pub(crate) fn write_config(&self, text: &str) {
        let project = self.root.join(".vibe");
        fixture(std::fs::create_dir_all(&project));
        fixture(std::fs::write(project.join("config.toml"), text));
    }

    /// The config of another folder (a chat's own project), written the way another program would.
    pub(crate) fn write_config_at(folder: &std::path::Path, text: &str) {
        fixture(std::fs::create_dir_all(folder.join(".vibe")));
        fixture(std::fs::write(folder.join(".vibe/config.toml"), text));
    }

    /// Make the fake chat report a previously interrupted turn on read and resume.
    pub(crate) fn interrupted_turn(&self) {
        fixture(std::fs::write(self.home.join("old-turn"), ""));
    }

    /// From now on `session/read` of an id the server does not know fails like Vibe's does (`not_found`).
    pub(crate) fn unknown_reads_fail(&self) {
        fixture(std::fs::write(self.home.join("unknown-read-fails"), ""));
    }

    pub(crate) fn remove_config(&self) {
        let _ = std::fs::remove_file(self.root.join(".vibe/config.toml"));
    }

    pub(crate) fn write_plugin_config(&self) {
        let folder = self.root.join(".vibe/plugins/probe");
        fixture(std::fs::create_dir_all(&folder));
        fixture(std::fs::write(
            folder.join("mcp.json"),
            r#"{"mcpServers":{"local":{"type":"stdio","command":"sh"}}}"#,
        ));
    }

    pub(crate) fn remove_plugin_config(&self) {
        fixture(std::fs::remove_file(
            self.root.join(".vibe/plugins/probe/mcp.json"),
        ));
    }

    /// The next channel the server is asked to open waits in `initialize` until `release`.
    pub(crate) fn hold_next_open(&self) {
        fixture(std::fs::write(self.home.join("hold-open"), ""));
    }

    pub(crate) fn release(&self) {
        fixture(std::fs::write(self.home.join("release"), ""));
    }

    /// The next `session/lease/subscribe` waits until `release_lease`.
    pub(crate) fn hold_next_lease_read(&self) {
        fixture(std::fs::write(self.home.join("hold-lease"), ""));
    }

    pub(crate) fn release_lease(&self) {
        fixture(std::fs::write(self.home.join("release-lease"), ""));
    }

    /// Returns once the server holds the request that `marker` names (`open-held`, `lease-held`), with that
    /// request's channel id. The server writes the marker only when it holds the request, so every step of the
    /// caller that comes before it has finished.
    pub(crate) async fn reached(&self, marker: &str) -> String {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(id) = std::fs::read_to_string(self.home.join(marker))
                    && !id.is_empty()
                {
                    return id;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|error| panic!("the server never held the request: {error}"))
    }

    /// Waits until the server has seen the close of `channel`.
    pub(crate) async fn closed(&self, channel: &str) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !self
                .log("closes")
                .iter()
                .any(|row| row["channel"] == channel)
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|error| {
            panic!("the channel that the refused request opened was never closed: {error}")
        });
    }

    pub(crate) fn log(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(self.home.join(name))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    pub(crate) fn sent(&self, method: &str) -> usize {
        self.log("calls")
            .iter()
            .filter(|call| call["method"] == method)
            .count()
    }

    pub(crate) async fn finish(self) {
        self.release();
        self.release_lease();
        self.core.shutdown().await;
        fixture(std::fs::remove_dir_all(self.root));
    }
}
