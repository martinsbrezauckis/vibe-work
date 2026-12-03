//! What the pinned Vibe does with a chat's instruction text when the app closes the chat and opens it again.
//! Uses the pinned Vibe with its interactive-client identity (the one that asks for a session title) and the local
//! loopback model; no real provider is contacted. Every wait is a barrier on an observed event, never a timer.
//!
//! Two facts the saved-instruction number rule relies on:
//! - a chat whose title request is still unanswered stays loaded inside Vibe when its channel is closed, and the next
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

struct ReleaseAuxiliary(Arc<std::sync::atomic::AtomicBool>);
impl Drop for ReleaseAuxiliary {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct Fixture {
    api: LocalModelApi,
    keys: Arc<vw_keys::KeyService>,
    core: crate::Core,
    root: tempfile::TempDir,
    _release: ReleaseAuxiliary,
}

fn is_title_request(request: &Value) -> bool {
    request["messages"]
        .to_string()
        .contains("You name coding-agent sessions")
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
    /// A new app on its own Vibe process. `hold_title`: the title request of the first turn is not answered.
    async fn start(hold_title: bool) -> Self {
        let base = std::env::var_os("VW_TEST_ROOT").map_or_else(std::env::temp_dir, PathBuf::from);
        std::fs::create_dir_all(&base).unwrap();
        let root = tempfile::tempdir_in(base).unwrap();
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(root.path().join("vibe-home")).unwrap();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        write_local_rows(root.path(), true, false);
        let api = LocalModelApi::start().await;
        let release = ReleaseAuxiliary(Arc::clone(&api.hold_auxiliary));
        api.hold_auxiliary.store(hold_title, Ordering::SeqCst);
        let keys = isolated_keys(root.path(), &api).await;
        let mut supervisor = core_config(root.path(), &work);
        // Vibe asks for a session title only for its interactive-client identity, not for the app's own.
        supervisor.initialize.client_info.entrypoint = Some(vw_protocol::AgentEntrypoint::Cli);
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
            _release: release,
        }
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
    async fn close_channel(&self, id: &str) -> (u32, bool) {
        let pid = self.core.status().server.pid.unwrap();
        let lease = self
            .root
            .path()
            .join("vibe-home/logs/session/active")
            .join(format!("{id}.lock.json"));
        let before: Value = serde_json::from_slice(&std::fs::read(&lease).unwrap()).unwrap();
        assert_eq!(before["session_id"], id);
        assert!(before["process_id"].as_u64().is_some_and(|id| id > 0));
        let connection = self.core.shared.channels.bound(id).unwrap();
        assert!(self.core.shared.channels.close(id).await);
        tokio::time::timeout(Duration::from_secs(10), connection.closed())
            .await
            .expect("the channel acknowledged its close");
        let held = std::fs::read(&lease).is_ok_and(|bytes| {
            serde_json::from_slice::<Value>(&bytes).is_ok_and(|after| after == before)
        });
        eprintln!(
            "parked lease launcher_pid={pid} runtime_pid={} unchanged={held}",
            before["process_id"]
        );
        (pid, held)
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
        self.api.hold_auxiliary.store(false, Ordering::SeqCst);
        self.core.shutdown().await;
        self.keys.shutdown().await;
        self.api.task.abort();
    }
}

/// A chat with one finished turn whose title request is still held, its channel closed, and NEW saved.
async fn parked_chat(fixture: &Fixture) -> (String, u32) {
    fixture
        .instructions(json!({"op":"write","scope":"personal","text":OLD}))
        .await;
    let id = fixture.new_chat().await;
    assert!(fixture.send(&id, FIRST).await.contains(OLD));
    // Barrier: Vibe's title request for the chat has arrived and is held, so the turn's tasks cannot settle.
    fixture
        .api
        .wait_request("title request", is_title_request)
        .await;
    let (pid, held) = fixture.close_channel(&id).await;
    assert!(
        held,
        "Vibe keeps the chat loaded and keeps its lease after the channel closed"
    );
    fixture
        .instructions(json!({"op":"write","scope":"personal","expected":OLD,"text":NEW}))
        .await;
    (id, pid)
}

#[tokio::test]
async fn a_resume_attaches_a_parked_runtime_that_still_has_the_old_text() {
    for run in 1..=RUNS {
        let fixture = Fixture::start(true).await;
        let (id, pid) = parked_chat(&fixture).await;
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
        let fixture = Fixture::start(false).await;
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
    for run in 1..=RUNS {
        let fixture = Fixture::start(true).await;
        let (id, pid) = parked_chat(&fixture).await;
        // The resume attaches the parked copy (the first fact); it is stopped before any message reaches it.
        fixture.raw_resume(&id).await;
        assert_eq!(fixture.core.status().server.pid, Some(pid));
        let stopped = fixture.stop_and_close(&id).await;
        assert_eq!(
            stopped["closed"], true,
            "run {run}: stop answered {stopped}"
        );
        // The title request is still held while the chat is opened again.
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
    for run in 1..=RUNS {
        let fixture = Fixture::start(true).await;
        let (id, _) = parked_chat(&fixture).await;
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
