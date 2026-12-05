//! What the pinned Vibe does with a chat's instruction text when the app closes the chat and opens it again.
//! Uses the pinned Vibe and a loopback model. The fixture controls when the first completed turn's task settles.
//!
//! Two facts the saved-instruction number rule relies on:
//! - a chat with a turn task still settling stays loaded inside Vibe when its channel is closed, and the next
//!   resume attaches that loaded copy, which still has the old instruction text;
//! - after `session/stop` answers `closed: true` and the app closed the channel, the next resume builds the chat again
//!   from the files, so a new instruction text is used, also for a chat that was loaded that way.
//!
//! The resume and turn go directly through the gate: these tests measure Vibe itself, not the app's automatic
//! instruction refresh, which otherwise switches a stale chat before the observation.
use super::*;

const OLD: &str = "End every answer with OLD_PARKED_GATE_MARKER.";
const NEW: &str = "End every answer with NEW_PARKED_GATE_MARKER.";
const FIRST: &str = "First message before the instruction change.";
const SECOND: &str = "Second message after the instruction change.";
const THIRD: &str = "Third message after the stop and the reopen.";
/// How often each fact is shown, each time in a new app with a new Vibe process.
const RUNS: usize = 5;

struct Fixture {
    api: LocalModelApi,
    keys: Arc<vw_keys::KeyService>,
    core: crate::Core,
    root: tempfile::TempDir,
}

struct ParkedRuntime {
    server: PathBuf,
    _root: tempfile::TempDir,
}

impl ParkedRuntime {
    async fn prepare() -> Self {
        let base = fixture_root();
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::tempdir_in(base).unwrap();
        let selected = server();
        let python = vw_supervisor::server_python(&selected).expect("the pinned Vibe interpreter");
        let fixture = root.path().join("prepare.py");
        std::fs::write(&fixture, include_str!("instruction_parked_fixture.py")).unwrap();
        let environment = root.path().join("runtime");
        let server_name = selected.file_name().unwrap();
        let output = tokio::process::Command::new(python)
            .args(["-I", "-B"])
            .arg(fixture)
            .arg(&environment)
            .arg(server_name)
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "prepare isolated Vibe fixture: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self {
            server: environment
                .join(if cfg!(windows) { "Scripts" } else { "bin" })
                .join(server_name),
            _root: root,
        }
    }
}

fn fixture_root() -> PathBuf {
    std::env::var_os("VW_TEST_ROOT").map_or_else(std::env::temp_dir, PathBuf::from)
}

fn system_text(request: &Value) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "system")
        .map(|message| message["content"].to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Fixture {
    /// A new app on its own Vibe process, optionally holding the first turn task after its idle projection.
    async fn start(parked_runtime: Option<&ParkedRuntime>) -> Self {
        let base = fixture_root();
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::tempdir_in(base).unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        write_local_rows(root.path(), true, false);
        let api = LocalModelApi::start().await;
        let keys = isolated_keys(root.path(), &api).await;
        let mut supervisor = core_config(root.path(), &work);
        if let Some(runtime) = parked_runtime {
            supervisor.program.clone_from(&runtime.server);
            supervisor.require_guarded_vibe = true;
            supervisor.extra_env.push((
                "VW_TEST_PARKED_TURN_READY".into(),
                root.path().join("turn-settlement.ready").into_os_string(),
            ));
        }
        supervisor.extra_env.extend(keys.vibe_env());
        let core = Box::pin(crate::Core::start(
            supervisor,
            keys.secret_provider(),
            NoPrompt,
            crate::CoreConfig {
                keys: Some(Arc::clone(&keys)),
                sessions_dir: Some(root.path().join("sessions")),
                instructions: crate::InstructionsConfig {
                    cli_home: Some(root.path().join("cli")),
                },
                ..crate::CoreConfig::default()
            },
        ))
        .await
        .unwrap();
        core.register_picked_folder(&work).unwrap();
        Self {
            api,
            keys,
            core,
            root,
        }
    }

    async fn wait_for_held_turn_task(&self) {
        let held = self.root.path().join("turn-settlement.ready");
        tokio::time::timeout(Duration::from_secs(90), async {
            while !held.is_file() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("the completed turn is still settling in Vibe");
    }

    async fn instructions(&self, request: Value) {
        self.core
            .execute(
                crate::Origin::Ui,
                serde_json::from_value(json!({"type":"instructions","request":request})).unwrap(),
            )
            .await
            .unwrap();
    }

    async fn new_chat(&self) -> String {
        let work = self.root.path().join("work");
        let started = self
            .core
            .execute(
                crate::Origin::Ui,
                crate::Command::StartSession {
                    agent_config: Some(
                        json!({"cwd":work,"approvalPolicy":"accept-edits","trustWorkspace":true}),
                    ),
                },
            )
            .await
            .unwrap();
        let crate::CommandResult::Session { snapshot, .. } = started else {
            panic!("chat started")
        };
        snapshot.session_id
    }

    /// Sends `text`, waits for that exact turn to complete, and returns the system prompt of that request.
    async fn send(&self, id: &str, text: &str) -> String {
        self.send_with(id, text, false).await
    }

    async fn send_with(&self, id: &str, text: &str, through_app: bool) -> String {
        let params = json!({"sessionId":id,"message":[{"type":"text","text":text}]});
        let started = if through_app {
            call(&self.core, "turn/start", params).await
        } else {
            self.core
                .shared
                .gate
                .call("turn/start", params, None)
                .await
                .expect("raw turn answered")
                .result
        };
        let turn_id = started["turn"]["id"]
            .as_str()
            .expect("raw turn has an id")
            .to_owned();
        let request = self
            .api
            .wait_request(text, |request| {
                request["stream"] == true && request["messages"].to_string().contains(text)
            })
            .await;
        tokio::time::timeout(Duration::from_secs(90), async {
            loop {
                let read = call(
                    &self.core,
                    "session/read",
                    json!({"sessionId":id,"turns":{"limit":50}}),
                )
                .await;
                let done = read["state"]["turns"].as_array().is_some_and(|all| {
                    all.iter()
                        .any(|turn| turn["id"] == turn_id && turn["status"] == "completed")
                }) && read["state"]["session"]["status"]["type"] == "idle";
                if done {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("turn {turn_id} did not complete"));
        system_text(&request)
    }

    /// Closes the channel and checks that the same runtime lease survived its close acknowledgement.
    /// The server process is a launcher on Windows; the lease identifies its Python child instead.
    async fn close_channel(&self, id: &str) -> (u32, u32, bool) {
        let pid = self.core.status().server.pid.unwrap();
        let lease = self
            .root
            .path()
            .join("vibe-home/logs/session/active")
            .join(format!("{id}.lock.json"));
        let before_bytes = std::fs::read(&lease).unwrap();
        let before: Value = serde_json::from_slice(&before_bytes).unwrap();
        assert_eq!(before["session_id"], id);
        let runtime_pid = u32::try_from(before["process_id"].as_u64().unwrap()).unwrap();
        assert_ne!(runtime_pid, 0);
        #[cfg(windows)]
        assert_ne!(
            runtime_pid, pid,
            "the native Vibe lease belongs to the venv launcher's child"
        );
        let connection = self.core.shared.channels.bound(id).unwrap();
        assert!(self.core.shared.channels.close(id).await);
        let closed = tokio::time::timeout(Duration::from_secs(10), connection.closed())
            .await
            .expect("the channel acknowledged its close");
        assert_eq!(closed.cause, vw_rpc::DeathCause::ClosedByClient);
        let held = std::fs::read(&lease).is_ok_and(|bytes| bytes == before_bytes);
        eprintln!("parked lease launcher_pid={pid} runtime_pid={runtime_pid} unchanged={held}");
        (pid, runtime_pid, held)
    }

    /// Resume on a channel without starting the app's deferred instruction refresh.
    async fn raw_resume(&self, id: &str) {
        self.core
            .shared
            .gate
            .call("session/resume", json!({"sessionId":id}), None)
            .await
            .expect("raw resume answered");
    }

    /// Vibe's own stop of the chat, then the app closes the channel: the two steps of a confirmed end.
    async fn stop_and_close(&self, id: &str) -> Value {
        let reply = self
            .core
            .shared
            .gate
            .call("session/stop", json!({"sessionId":id}), None)
            .await
            .expect("session/stop answered");
        self.core.shared.channels.close(id).await;
        reply.result
    }

    async fn finish(self) {
        self.core.shutdown().await;
        self.keys.shutdown().await;
        self.api.task.abort();
    }
}

/// A chat with one finished turn still settling, its channel closed, and NEW saved.
async fn parked_chat(fixture: &Fixture) -> (String, u32, u32) {
    fixture
        .instructions(json!({"op":"write","scope":"personal","text":OLD}))
        .await;
    let id = fixture.new_chat().await;
    assert!(fixture.send(&id, FIRST).await.contains(OLD));
    fixture.wait_for_held_turn_task().await;
    let (pid, runtime_pid, held) = fixture.close_channel(&id).await;
    assert!(
        held,
        "Vibe keeps the chat loaded and keeps its lease after the channel closed"
    );
    fixture
        .instructions(json!({"op":"write","scope":"personal","expected":OLD,"text":NEW}))
        .await;
    (id, pid, runtime_pid)
}

#[tokio::test]
async fn a_resume_attaches_a_parked_runtime_that_still_has_the_old_text() {
    let runtime = ParkedRuntime::prepare().await;
    for run in 1..=RUNS {
        let fixture = Fixture::start(Some(&runtime)).await;
        let (id, pid, _) = parked_chat(&fixture).await;
        fixture.raw_resume(&id).await;
        assert_eq!(fixture.core.status().server.pid, Some(pid));
        let system = fixture.send(&id, SECOND).await;
        let (old, new) = (system.contains(OLD), system.contains(NEW));
        eprintln!(
            "parked-gate a run={run}/{RUNS} parked_attached=true old_text={old} new_text={new}"
        );
        fixture.finish().await;
        assert!(
            old && !new,
            "run {run}: the resume must attach the old copy"
        );
    }
}

#[tokio::test]
async fn after_a_confirmed_stop_and_close_the_next_resume_uses_the_new_text() {
    for run in 1..=RUNS {
        // The chat is open and has run a turn with the old text; nothing is parked.
        let fixture = Fixture::start(None).await;
        fixture
            .instructions(json!({"op":"write","scope":"personal","text":OLD}))
            .await;
        let id = fixture.new_chat().await;
        assert!(fixture.send(&id, FIRST).await.contains(OLD));
        fixture
            .instructions(json!({"op":"write","scope":"personal","expected":OLD,"text":NEW}))
            .await;
        let stopped = fixture.stop_and_close(&id).await;
        assert_eq!(
            stopped["closed"], true,
            "run {run}: stop answered {stopped}"
        );
        fixture.raw_resume(&id).await;
        let system = fixture.send(&id, THIRD).await;
        let (old, new) = (system.contains(OLD), system.contains(NEW));
        eprintln!(
            "parked-gate b_open run={run}/{RUNS} stop_closed=true old_text={old} new_text={new}"
        );
        fixture.finish().await;
        assert!(
            new && !old,
            "run {run}: the reopened chat must use the new text"
        );
    }
}

#[tokio::test]
async fn after_a_confirmed_stop_and_close_a_parked_chat_also_uses_the_new_text() {
    let runtime = ParkedRuntime::prepare().await;
    for run in 1..=RUNS {
        let fixture = Fixture::start(Some(&runtime)).await;
        let (id, pid, _) = parked_chat(&fixture).await;
        // The resume attaches the parked copy (the first fact); it is stopped before any message reaches it.
        fixture.raw_resume(&id).await;
        assert_eq!(fixture.core.status().server.pid, Some(pid));
        let stopped = fixture.stop_and_close(&id).await;
        assert_eq!(
            stopped["closed"], true,
            "run {run}: stop answered {stopped}"
        );
        fixture.raw_resume(&id).await;
        let system = fixture.send(&id, THIRD).await;
        let (old, new) = (system.contains(OLD), system.contains(NEW));
        eprintln!(
            "parked-gate b_parked run={run}/{RUNS} stop_closed=true old_text={old} new_text={new}"
        );
        fixture.finish().await;
        assert!(
            new && !old,
            "run {run}: the reopened chat must use the new text"
        );
    }
}

#[tokio::test]
async fn app_resume_refreshes_a_parked_chat_before_sending_new_work() {
    let runtime = ParkedRuntime::prepare().await;
    for run in 1..=RUNS {
        let fixture = Fixture::start(Some(&runtime)).await;
        let (id, _, runtime_pid) = parked_chat(&fixture).await;
        if run == 1 {
            assert_foreign_resume_refused(&fixture, &id, runtime_pid).await;
        }
        fixture
            .core
            .execute(
                crate::Origin::Ui,
                crate::Command::ResumeSession {
                    session_id: id.clone(),
                    agent_config: None,
                },
            )
            .await
            .expect("app resume answered");
        let system = fixture.send_with(&id, SECOND, true).await;
        let (old, new) = (system.contains(OLD), system.contains(NEW));
        eprintln!("parked-gate app run={run}/{RUNS} old_text={old} new_text={new}");
        fixture.finish().await;
        assert!(
            new && !old,
            "run {run}: the app must send the saved instructions"
        );
    }
}

/// The same parked lease is foreign to a second Core and its independent Vibe process.
async fn assert_foreign_resume_refused(fixture: &Fixture, id: &str, holder_pid: u32) {
    let second_home = fixture.root.path().join("second");
    std::fs::create_dir_all(second_home.join("home")).unwrap();
    let work = fixture.root.path().join("work");
    let mut supervisor = core_config(&second_home, &work);
    supervisor.vibe_home = fixture.root.path().join("vibe-home");
    let second = Box::pin(crate::Core::start(
        supervisor,
        Arc::new(vw_supervisor::NoSecret),
        NoPrompt,
        crate::CoreConfig {
            sessions_dir: Some(second_home.join("sessions")),
            ..crate::CoreConfig::default()
        },
    ))
    .await
    .unwrap();
    second.register_picked_folder(&work).unwrap();
    let second_pid = second.status().server.pid.unwrap();
    assert_ne!(second_pid, fixture.core.status().server.pid.unwrap());
    assert_eq!(second.session_holder(id).await.unwrap(), Some(holder_pid));
    let refused = second
        .execute(
            crate::Origin::Ui,
            crate::Command::ResumeSession {
                session_id: id.to_owned(),
                agent_config: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, crate::ErrorCode::Denied);
    assert_eq!(refused.server_code.as_deref(), Some("sessionHeld"));
    assert!(!second.shared.channels.has_channel(id));
    eprintln!("parked foreign resume refused launcher_pid={second_pid} holder_pid={holder_pid}");
    second.shutdown().await;
}
