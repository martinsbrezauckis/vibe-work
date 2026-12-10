//! A chat that Vibe started without the app's own plugin (one of its files was held open by another program at that
//! moment) is repaired: the core reads Vibe's plugin list after the start, re-pins the chat through the existing
//! reload path until the plugin is back (bounded), keeps the AGENTS.md note in step with what Vibe really loaded, and
//! leaves the chat usable when the plugin never comes back.
//! Over a deterministic stdio mux peer (`restore_cancel_tests.rs` style): the peer's plugin list answers "missing, with
//! the issue" while the file `locked` exists in its home and "loaded" after it is removed; it logs every call.
//! PREDICT (written before the change): the core never reads the list nor re-pins, so
//! `a_chat_started_while_the_plugin_is_unreadable_gets_it_back_when_the_file_is_free` times out waiting for the
//! `plugin/reload` and the note stays as the file check at start wrote it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{BuiltinPlugin, Core, CoreConfig, CoreError, Origin};

const SERVER: &str = r"#!/usr/bin/env python3
import json, os, pathlib, sys
home = pathlib.Path(os.environ['VIBE_HOME'])
root = (home / 'plugin-root').read_text().strip()
def emit(frame):
    print(json.dumps(frame), flush=True)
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
        result = {'serverInfo':{'name':'builtin-plugin-test','version':'0'}}
    elif method == 'session/list':
        result = {'items':[], 'nextCursor':None}
    elif method in ('session/start', 'session/read', 'session/resume'):
        if method == 'session/start':
            sid = 'other-chat' if pathlib.Path(params.get('agentConfig', {}).get('cwd', '')).name == 'other-chat' else 'chat'
            lost = home / ('session-lost-' + sid)
            if (home / 'locked').exists():
                lost.touch()
            elif lost.exists():
                lost.unlink()
        result = {'state':{'session':{'id':sid,'cwd':str(home.parent),
            'status':{'type':'idle'}},'turns':[], 'history':[], 'eventId':0}}
    elif method == 'session/approvalPolicy/update':
        result = {'runtime':{'activeApprovalPolicy':{'name':params['approvalPolicy']}}}
    elif method == 'loops/list':
        result = {'loops':[]}
    elif method == 'config/read':
        result = {'config':{'models':[]}}
    elif method == 'plugin/reload' and (home / 'fail-reload').exists():
        answer = dict(frame)
        answer['message'] = {'jsonrpc':'2.0', 'id':message['id'], 'error':{'code':-32000, 'message':'reload refused INERT-REMOTE-MARKER'}}
        emit(answer)
        continue
    elif method == 'plugin/reload':
        lost = home / ('session-lost-' + sid)
        if not (home / 'locked').exists() and lost.exists():
            lost.unlink()
        (home / 'reloaded').touch()
        result = {}
    elif method == 'plugin_catalog/read':
        if (home / 'reloaded').exists() and (home / 'fail-post-reload-catalog').exists():
            answer = dict(frame)
            answer['message'] = {'jsonrpc':'2.0', 'id':message['id'], 'error':{'code':-32000, 'message':'catalog unavailable'}}
            emit(answer)
            continue
        plugins = [{'name':'vibe', 'scope':'builtin', 'pinnedRoot':root+'/vibe', 'installedRoot':None}]
        if not (home / ('session-lost-' + sid)).exists():
            plugins.append({'name':'vw', 'scope':'builtin', 'pinnedRoot':root+'/pinned/vw', 'installedRoot':root+'/vw'})
        if (home / 'reloaded').exists():
            plugins.append({'name':'other', 'scope':'project', 'pinnedRoot':root+'/other', 'installedRoot':root+'/other'})
        result = {'plugins':{'plugins':plugins}}
    elif method == 'skills/installed':
        skills = []
        if not (home / ('session-lost-' + sid)).exists():
            skills = [{'name':'vw:app', 'source':'plugin', 'scope':'builtin', 'active':True, 'path':root+'/pinned/vw/skills/app/SKILL.md'},
                      {'name':'vw:git', 'source':'plugin', 'scope':'builtin', 'active':True, 'path':root+'/pinned/vw/skills/git/SKILL.md'}]
        result = {'skills':skills, 'issues':[]}
    elif method == 'skills/list' and (home / 'fail-skills-list').exists():
        answer = dict(frame)
        answer['message'] = {'jsonrpc':'2.0', 'id':message['id'], 'error':{'code':-32000, 'message':'skills unavailable INERT-REMOTE-MARKER'}}
        emit(answer)
        continue
    elif method == 'skills/list':
        skills = [{'name':'vibe:vibe'}]
        if not (home / ('session-lost-' + sid)).exists():
            skills += [{'name':'vw:app', 'source':'plugin', 'scope':'builtin', 'path':None},
                       {'name':'vw:git', 'source':'plugin', 'scope':'builtin', 'path':None}]
        result = {'skills':skills}
    elif method == 'plugins/local/list':
        plugins = [{'name':'vibe','scope':'builtin'}]
        issues = []
        if (home / 'locked').exists():
            issues = [{'file': root + '/vw', 'message': 'Failed to digest plugin contents: [Errno 13] Permission denied: ' + root + '/vw/skills/git/SKILL.md; description=PLANTED-DESC-VALUE', 'projectRoot': None}]
        else:
            plugins.append({'name':'vw','scope':'builtin'})
        result = {'plugins':plugins, 'issues':issues, 'warnings':[], 'remoteSyncing':False}
    else:
        result = {}
    answer = dict(frame)
    answer['message'] = {'jsonrpc':'2.0', 'id':message['id'], 'result':result}
    emit(answer)
";

struct Rig {
    core: Arc<Core>,
    root: PathBuf,
    home: PathBuf,
}

// Fixture setup failures must fail the test at the point where the fixture is prepared.
#[allow(clippy::unwrap_used)]
impl Rig {
    /// A core over the peer, the plugin folder present, its file held open (`locked`) or not.
    async fn new(name: &str, locked: bool, budget: Duration, every: Duration) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root =
            std::env::temp_dir().join(format!("vw-builtin-plugin-{name}-{}", std::process::id()));
        let home = root.join("vibe");
        let plugin = root.join("plugin");
        std::fs::create_dir_all(plugin.join("vw")).unwrap();
        std::fs::create_dir_all(plugin.join("other")).unwrap();
        std::fs::write(plugin.join("vw").join("plugin.json"), "{}").unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("plugin-root"), plugin.to_str().unwrap()).unwrap();
        if locked {
            std::fs::write(home.join("locked"), "").unwrap();
        }
        // What the app's start wrote from the file check: the note is on.
        crate::working_note::write(&home, true).unwrap();
        let program = root.join("server.py");
        std::fs::write(&program, SERVER).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let supervisor = vw_supervisor::SupervisorConfig::new(program, home.clone(), root.clone());
        let mut builtin = BuiltinPlugin::new(&plugin);
        builtin.budget = budget;
        builtin.every = every;
        let core = Box::pin(Core::start(
            supervisor,
            Arc::new(vw_supervisor::NoSecret),
            crate::refresh_notice_tests::AlwaysAllow,
            CoreConfig {
                reopen_timeout: Duration::from_secs(2),
                instructions: crate::InstructionsConfig {
                    cli_home: Some(root.join("cli")),
                },
                builtin_plugin: Some(builtin),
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

    async fn start_chat(&self) {
        self.core
            .forward(
                Origin::Ui,
                "session/start",
                json!({"agentConfig": {"cwd": self.root.to_str().unwrap()}}),
                None,
            )
            .await
            .unwrap();
    }

    async fn start_other_chat(&self) {
        let cwd = self.root.join("other-chat");
        std::fs::create_dir_all(&cwd).unwrap();
        self.core
            .forward(
                Origin::Ui,
                "session/start",
                json!({"agentConfig": {"cwd": cwd.to_str().unwrap()}}),
                None,
            )
            .await
            .unwrap();
    }

    fn calls(&self, method: &str) -> usize {
        std::fs::read_to_string(self.home.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|call| call["method"] == method)
            .count()
    }

    fn note_on(&self) -> bool {
        std::fs::read_to_string(self.home.join("AGENTS.md"))
            .is_ok_and(|text| text.contains(crate::working_note::BEGIN))
    }

    async fn until(&self, what: &str, seconds: u64, mut done: impl FnMut(&Self) -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(seconds);
        while !done(self) {
            assert!(
                tokio::time::Instant::now() < end,
                "waited {seconds} s for: {what}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn finish(self) {
        self.core.shutdown().await;
        std::fs::remove_dir_all(Path::new(&self.root)).unwrap();
    }
}

#[tokio::test]
async fn a_chat_started_while_the_plugin_is_unreadable_gets_it_back_when_the_file_is_free() {
    let rig = Rig::new(
        "regain",
        true,
        Duration::from_secs(60),
        Duration::from_millis(100),
    )
    .await;
    assert!(rig.note_on(), "the file check at start wrote the note");
    rig.start_chat().await;
    // The shared note is fixed at launch, including while this chat lacks the plugin.
    rig.until("the chat's skills are read after the start", 5, |r| {
        r.calls("skills/list") >= 1
    })
    .await;
    assert!(
        rig.note_on(),
        "one chat may not remove another chat's instructions"
    );
    // The other program lets go. The chat still has what it pinned at its start, so only a re-pin brings the plugin
    // back (a fresh plugin list alone does not), and the note with it.
    std::fs::remove_file(rig.home.join("locked")).unwrap();
    rig.until("a plugin/reload for the chat and the note back", 10, |r| {
        r.calls("plugin/reload") >= 1 && r.note_on()
    })
    .await;
    // The repair reads the session roots again right after the reload answers; wait for that read, or the checks
    // below race it.
    rig.until("the session roots read after the reload", 10, |r| {
        let text = std::fs::read_to_string(r.home.join("calls")).unwrap_or_default();
        let methods: Vec<String> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|call| call["method"].as_str().map(str::to_owned))
            .collect();
        methods
            .iter()
            .position(|m| m == "plugin/reload")
            .is_some_and(|at| methods[at + 1..].iter().any(|m| m == "plugin_catalog/read"))
    })
    .await;
    let reloads: Vec<Value> = std::fs::read_to_string(rig.home.join("calls"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|call| call["method"] == "plugin/reload")
        .collect();
    assert!(
        reloads
            .iter()
            .all(|call| call["params"]["sessionId"] == "chat"),
        "{reloads:?}"
    );
    let calls: Vec<Value> = std::fs::read_to_string(rig.home.join("calls"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let reload = calls
        .iter()
        .position(|call| call["method"] == "plugin/reload")
        .unwrap();
    assert!(
        calls[..reload]
            .iter()
            .any(|call| call["method"] == "plugin_catalog/read"),
        "record session roots before reloading"
    );
    assert!(
        calls[reload + 1..]
            .iter()
            .any(|call| call["method"] == "plugin_catalog/read"),
        "read session roots after reloading"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_that_has_the_plugin_is_left_alone() {
    let rig = Rig::new(
        "loaded",
        false,
        Duration::from_secs(60),
        Duration::from_millis(100),
    )
    .await;
    rig.start_chat().await;
    rig.until("the chat's skills are read after the start", 5, |r| {
        r.calls("skills/list") >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        rig.calls("plugin/reload"),
        0,
        "nothing to repair, nothing re-pinned"
    );
    assert!(rig.note_on(), "the note stays");
    assert_eq!(rig.calls("skills/list"), 1, "one read, not a poll");
    assert_eq!(
        rig.calls("plugins/local/list"),
        0,
        "the issues are only read for a plugin that is missing"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_plugin_that_never_comes_back_is_given_up_after_the_budget_and_the_chat_stays_usable() {
    let rig = Rig::new(
        "giveup",
        true,
        Duration::from_millis(900),
        Duration::from_millis(150),
    )
    .await;
    rig.start_chat().await;
    rig.until("the first read of the chat's skills", 5, |r| {
        r.calls("skills/list") >= 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let reloads = rig.calls("plugin/reload");
    let reads = rig.calls("skills/list");
    assert!(
        (1..=8).contains(&reloads),
        "re-pins are bounded by the budget: {reloads}"
    );
    assert!(reads <= 10, "reads are bounded by the budget: {reads}");
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        rig.calls("plugin/reload"),
        reloads,
        "no re-pin after the budget"
    );
    assert!(
        rig.note_on(),
        "a broken chat leaves shared instructions alone"
    );
    assert!(
        !rig.core.shared.plugin_refresh.pending("chat"),
        "nothing stays pending: later sends are not refused"
    );
    rig.finish().await;
}

#[tokio::test]
async fn one_chat_losing_the_plugin_does_not_remove_another_chats_shared_note() {
    let rig = Rig::new(
        "two-chats",
        false,
        Duration::from_secs(3),
        Duration::from_millis(100),
    )
    .await;
    rig.start_other_chat().await;
    rig.until("the first chat's skills", 5, |r| {
        r.calls("skills/list") >= 1
    })
    .await;
    std::fs::write(rig.home.join("locked"), "").unwrap();
    rig.start_chat().await;
    rig.until("the second chat's skills", 5, |r| {
        r.calls("skills/list") >= 2
    })
    .await;
    assert!(
        rig.note_on(),
        "the loaded chat keeps the shared launch note"
    );
    std::fs::remove_file(rig.home.join("locked")).unwrap();
    rig.until("the lost chat repairs", 5, |r| {
        r.calls("plugin/reload") >= 1
    })
    .await;
    assert!(rig.note_on(), "repair does not rewrite the shared note");
    rig.finish().await;
}

#[test]
fn a_foreign_vw_skill_does_not_count_as_the_bundled_plugin() {
    let folder = Path::new("/bundle/plugin/vw");
    let skills = json!({"skills": [
        {"name":"vw:app", "source":"plugin", "scope":"project", "path":null},
        {"name":"vw:git", "source":"local", "scope":"global", "path":null}
    ]});
    let installed = json!({"skills": [{"name":"vw:app", "source":"plugin", "scope":"project", "active":true, "path":"/project/.vibe/plugins/vw/skills/app/SKILL.md"}]});
    let no_app = json!({"plugins":{"plugins":[{"name":"vw", "scope":"project", "installedRoot":"/project/.vibe/plugins/vw", "pinnedRoot":"/session/project-vw"}]}});
    assert!(!super::reading(&skills, &installed, &no_app, None, folder).loaded);
    let own = json!({"skills": [{"name":"vw:app", "source":"plugin", "scope":"builtin", "path":null, "active":true}]});
    let own_installed = json!({"skills": [{"name":"vw:app", "source":"plugin", "scope":"builtin", "path":"/session/bundled-vw/skills/app/SKILL.md", "active":true}]});
    let own_catalog = json!({"plugins":{"plugins":[{"name":"vw", "scope":"builtin", "installedRoot":"/bundle/plugin/vw", "pinnedRoot":"/session/bundled-vw"}]}});
    assert!(super::reading(&own, &own_installed, &own_catalog, None, folder).loaded);
    let wrong_path = json!({"skills": [{"name":"vw:app", "source":"plugin", "scope":"builtin", "path":"/session/other-vw/skills/app/SKILL.md", "active":true}]});
    assert!(!super::reading(&own, &wrong_path, &own_catalog, None, folder).loaded);
}

#[derive(Clone)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::ErrorKind::Other)?
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn repair_reports_roots_added_by_the_session_reload() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let output = Arc::clone(&captured);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogBuffer(Arc::clone(&output)))
        .with_ansi(false)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let rig = Rig::new(
        "new-root",
        true,
        Duration::from_secs(3),
        Duration::from_millis(100),
    )
    .await;
    rig.start_chat().await;
    rig.until("skills read", 5, |r| r.calls("skills/list") >= 1)
        .await;
    std::fs::remove_file(rig.home.join("locked")).unwrap();
    rig.until("reload", 5, |r| r.calls("plugin/reload") >= 1)
        .await;
    rig.until("rechecked skills", 5, |r| r.calls("skills/list") >= 2)
        .await;
    let logs = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("plugin root added by repair") && logs.contains("/other"),
        "{logs}"
    );
    // Vibe's issue text can quote the plugin's manifest: the log carries the place and a count only.
    assert!(
        !logs.contains("PLANTED-DESC-VALUE") && !logs.contains("Permission denied"),
        "{logs}"
    );
    assert!(logs.contains("issue_count=1"), "{logs}");
    // The first confirmation that the plugin is missing is a warning, before any re-pin.
    assert!(
        logs.contains("is missing from this chat") && logs.contains("WARN"),
        "{logs}"
    );
    rig.finish().await;
}

#[tokio::test]
async fn repair_warns_when_post_reload_root_audit_fails() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let output = Arc::clone(&captured);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogBuffer(Arc::clone(&output)))
        .with_ansi(false)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let rig = Rig::new(
        "failed-post-reload-catalog",
        true,
        Duration::from_secs(3),
        Duration::from_millis(100),
    )
    .await;
    assert!(std::fs::write(rig.home.join("fail-post-reload-catalog"), "").is_ok());
    rig.start_chat().await;
    rig.until("pre-reload catalog read", 5, |r| {
        r.calls("plugin_catalog/read") >= 2
    })
    .await;
    assert!(std::fs::remove_file(rig.home.join("locked")).is_ok());
    rig.until("post-reload catalog read", 5, |r| {
        r.calls("plugin/reload") >= 1 && r.calls("plugin_catalog/read") >= 3
    })
    .await;
    rig.until("root audit warning", 5, |_| {
        captured.lock().is_ok_and(|log| {
            String::from_utf8_lossy(&log).contains("plugin root audit failed after reload")
        })
    })
    .await;
    let logs = captured
        .lock()
        .map(|log| String::from_utf8_lossy(&log).into_owned())
        .unwrap_or_default();
    assert!(
        logs.contains("WARN") && logs.contains("session_id=\"chat\""),
        "{logs}"
    );
    rig.finish().await;
}

fn capture() -> (Arc<Mutex<Vec<u8>>>, tracing::subscriber::DefaultGuard) {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let output = Arc::clone(&captured);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogBuffer(Arc::clone(&output)))
        .with_ansi(false)
        .finish();
    (captured, tracing::subscriber::set_default(subscriber))
}

#[tokio::test]
async fn an_early_read_failure_of_the_repair_is_a_warning_not_a_debug_line() {
    let (captured, _guard) = capture();
    let rig = Rig::new(
        "early-read-failed",
        true,
        Duration::from_secs(3),
        Duration::from_millis(100),
    )
    .await;
    assert!(std::fs::write(rig.home.join("fail-skills-list"), "").is_ok());
    rig.start_chat().await;
    rig.until("read-failure warning", 5, |_| {
        captured.lock().is_ok_and(|log| {
            let text = String::from_utf8_lossy(&log);
            text.contains("WARN") && text.contains("skills could not be read")
        })
    })
    .await;
    let logs = captured
        .lock()
        .map(|log| String::from_utf8_lossy(&log).into_owned())
        .unwrap_or_default();
    assert!(logs.contains("skills/list"), "{logs}");
    assert!(!logs.contains("INERT-REMOTE-MARKER"), "{logs}");
    rig.finish().await;
}

#[test]
fn an_issue_reading_keeps_the_place_and_never_the_message() {
    let folder = Path::new("/app/plugin/vw");
    let plugins = json!({"issues": [
        {"file": "/app/plugin/vw/skills/git/SKILL.md", "severity": "error", "message": "bad description: PLANTED-DESC-VALUE"},
        {"file": "/elsewhere/other", "message": "unrelated"}
    ]});
    let reading = super::reading(&json!({}), &json!({}), &json!({}), Some(&plugins), folder);
    assert_eq!(
        reading.issues,
        vec!["skills/git/SKILL.md (error)".to_owned()]
    );
}

#[test]
fn a_failure_line_names_the_method_and_code_never_the_server_text() {
    let remote = vw_rpc::RpcError::Remote {
        method: "skills/list".to_owned(),
        error: serde_json::from_value(
            json!({"code": "not_found", "message": "INERT-REMOTE-MARKER", "data": null}),
        )
        .unwrap_or_else(|error| panic!("{error}")),
    };
    let line = super::failure(&remote);
    assert!(
        line.contains("skills/list") && line.contains("not_found"),
        "{line}"
    );
    assert!(!line.contains("INERT-REMOTE-MARKER"), "{line}");
}

#[test]
fn a_core_failure_line_never_carries_the_message() {
    let error = CoreError::new(
        crate::error::ErrorCode::ServerError,
        "reload refused INERT-REMOTE-MARKER",
    )
    .with_method("plugin/reload");
    let line = super::core_failure(&error);
    assert!(
        line.contains("plugin/reload") && line.contains("serverError"),
        "{line}"
    );
    assert!(!line.contains("INERT-REMOTE-MARKER"), "{line}");
}

#[tokio::test]
async fn a_failed_repin_logs_its_kind_and_not_the_servers_text() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let output = Arc::clone(&captured);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogBuffer(Arc::clone(&output)))
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let rig = Rig::new(
        "failed-repin",
        true,
        Duration::from_secs(2),
        Duration::from_millis(100),
    )
    .await;
    assert!(std::fs::write(rig.home.join("fail-reload"), "").is_ok());
    rig.start_chat().await;
    rig.until("re-pin attempt", 5, |r| r.calls("plugin/reload") >= 1)
        .await;
    rig.until("re-pin log", 5, |_| {
        captured
            .lock()
            .is_ok_and(|log| String::from_utf8_lossy(&log).contains("re-pin did not finish"))
    })
    .await;
    let logs = captured
        .lock()
        .map(|log| String::from_utf8_lossy(&log).into_owned())
        .unwrap_or_default();
    assert!(logs.contains("plugin/reload"), "{logs}");
    assert!(!logs.contains("INERT-REMOTE-MARKER"), "{logs}");
    rig.finish().await;
}

/// A log line that prints a whole Vibe error carries the server's own message. In the plugin check and the plugin
/// refresh, the only warnings that print an error whole are the two local ones named here (a config-file error and a
/// refusal the core wrote itself); every other one goes through `failure` or `core_failure`.
#[test]
fn no_plugin_warning_prints_a_vibe_error_whole() {
    let mut loose = Vec::new();
    for (file, source) in [
        ("builtin_plugin.rs", include_str!("builtin_plugin.rs")),
        ("plugin_refresh.rs", include_str!("plugin_refresh.rs")),
    ] {
        for line in source.lines() {
            let logs = ["warn!(", "error!(", "debug!(", "info!("]
                .iter()
                .any(|level| line.contains(level));
            let whole = line.contains("%error") || line.contains("error.message");
            let local = line
                .contains("MCP discovery withheld while command servers cannot be checked")
                || line.contains("project MCP refresh refused");
            if logs && whole && !local {
                loose.push(format!("{file}: {}", line.trim()));
            }
        }
    }
    assert!(loose.is_empty(), "{loose:#?}");
}
