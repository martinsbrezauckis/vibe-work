//! A Stop that Vibe refuses with a typed error gets one plain sentence; every other failure keeps its own text.
//! Over an in-memory Vibe peer, so the answers come from the test and no timer decides anything.
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use vw_rpc::RpcError;

use crate::{ErrorCode, Origin, error::CoreError};

use vw_vocabulary::texts::{STOP_NOT_CONFIRMED as CHAT, STOP_SUBAGENT_NOT_CONFIRMED as SUBAGENT};

fn remote(method: &str, code: &str, message: &str) -> RpcError {
    RpcError::Remote {
        method: method.to_owned(),
        error: serde_json::from_value(json!({"code": code, "message": message, "data": {}}))
            .unwrap(),
    }
}

#[test]
fn a_refused_interrupt_gets_the_chat_sentence_and_keeps_its_codes() {
    for code in [
        "internal_error",
        "stale_turn",
        "not_found",
        "invalid_params",
        "conflict",
    ] {
        let refused = remote("turn/interrupt", code, "Vibe's own words for it");
        let mapped = CoreError::from_rpc("turn/interrupt", &refused);
        assert_eq!(mapped.message, CHAT, "{code}");
        assert_eq!(mapped.code, ErrorCode::ServerError, "{code}");
        assert_eq!(mapped.server_code.as_deref(), Some(code));
        assert_eq!(mapped.method.as_deref(), Some("turn/interrupt"));
    }
}

#[test]
fn a_refused_subagent_interrupt_gets_the_subagent_sentence_and_keeps_its_codes() {
    let refused = remote("session/subagents/interrupt", "internal_error", "boom");
    let mapped = CoreError::from_rpc("session/subagents/interrupt", &refused);
    assert_eq!(mapped.message, SUBAGENT);
    assert_eq!(mapped.code, ErrorCode::ServerError);
    assert_eq!(mapped.server_code.as_deref(), Some("internal_error"));
    assert_eq!(
        mapped.method.as_deref(),
        Some("session/subagents/interrupt")
    );
}

#[test]
fn no_active_turn_keeps_its_exact_text() {
    for method in ["turn/interrupt", "session/subagents/interrupt"] {
        let ended = remote(method, "conflict", "No active turn");
        let mapped = CoreError::from_rpc(method, &ended);
        assert_eq!(
            mapped.message,
            format!("{method} failed: No active turn (conflict)")
        );
        assert_eq!(mapped.server_code.as_deref(), Some("conflict"));
        assert!(crate::stops::took::<()>(&Err(mapped), &["chat".to_owned()]));
    }
}

#[test]
fn no_active_turn_near_matches_are_refusals_not_taken() {
    let mut raw_near = CoreError::from_rpc(
        "turn/interrupt",
        &remote("turn/interrupt", "conflict", "No active turn"),
    );
    raw_near.message = "turn/interrupt failed: No active turn; marker (conflict)".to_owned();
    assert!(!crate::stops::took::<()>(
        &Err(raw_near),
        &["chat".to_owned()]
    ));
    for (method, sentence) in [
        ("turn/interrupt", CHAT),
        ("session/subagents/interrupt", SUBAGENT),
    ] {
        for message in ["No active turn; marker", "marker No active turn"] {
            let mapped = CoreError::from_rpc(method, &remote(method, "conflict", message));
            assert_eq!(mapped.message, sentence, "{method}: {message}");
            assert!(!crate::stops::took::<()>(
                &Err(mapped),
                &["chat".to_owned()]
            ));
        }
    }
}

#[test]
fn only_the_two_stop_methods_and_a_typed_refusal_choose_the_sentences() {
    // The same words under another method, or a refusal of another method, stay raw: nothing is chosen by text.
    let wording = remote("turn/start", "internal_error", "turn/interrupt failed");
    assert_eq!(
        CoreError::from_rpc("turn/start", &wording).message,
        wording.to_string()
    );
    let other = remote("config/write", "internal_error", "boom");
    assert_eq!(
        CoreError::from_rpc("config/write", &other).message,
        "config/write failed: boom (internal_error)"
    );
    // A timeout, a lost connection and a dead server keep their own sentences.
    let timeout = RpcError::Timeout {
        method: "turn/interrupt".to_owned(),
        id: 5,
        after: Duration::from_secs(7),
    };
    assert_eq!(
        CoreError::from_rpc("turn/interrupt", &timeout).message,
        timeout.to_string()
    );
    let dead = |cause| {
        RpcError::ServerDead(Box::new(vw_rpc::DeathReport {
            cause,
            exit: None,
            stderr_tail: Vec::new(),
        }))
    };
    for method in ["turn/interrupt", "session/subagents/interrupt"] {
        let closed = dead(vw_rpc::DeathCause::ClosedByClient);
        assert_eq!(
            CoreError::from_rpc(method, &closed).message,
            "Vibe could not finish this request. Try again when Vibe reconnects."
        );
        let wedged = dead(vw_rpc::DeathCause::Wedged {
            method: method.to_owned(),
            id: 9,
            after: Duration::from_secs(7),
        });
        assert_eq!(
            CoreError::from_rpc(method, &wedged).message,
            crate::error::STOP_RESTART_MESSAGE
        );
    }
}

use std::fmt::Write;
use std::sync::{Arc, Mutex};
use tracing::{Event, Metadata, Subscriber, field::Visit, span};

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<String>>);
struct Fields<'a>(&'a mut String);
impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        write!(self.0, " {}={value:?}", field.name()).unwrap();
    }
}
impl Subscriber for Logs {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut output = self.0.lock().unwrap();
        event.record(&mut Fields(&mut output));
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

#[tokio::test]
async fn refused_stop_keeps_raw_details_out_of_logs_events_and_debug() {
    let core = crate::offline_core::start("refused-stop-log").await;
    let raw_text = format!(
        "No active turn; raw-marker-{}-must-not-be-logged",
        "x".repeat(400)
    );
    let rpc = remote("turn/interrupt", "internal_error", &raw_text);
    let mapped = CoreError::from_rpc("turn/interrupt", &rpc);
    let logs = Logs::default();
    let _uncaptured = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    {
        let _capture = tracing::subscriber::set_default(logs.clone());
        core.note_failure(Origin::DebugApi, "interruptTurn", &mapped);
    }
    let log = logs.0.lock().unwrap().clone();
    assert!(
        !log.contains("raw-marker-"),
        "raw reason leaked into command log: {log}"
    );
    assert!(
        log.contains(CHAT),
        "plain reason missing from command log: {log}"
    );
    assert!(
        log.contains("internal_error"),
        "server code missing from command log: {log}"
    );
    assert_eq!(mapped.message, CHAT);
    assert!(
        !serde_json::to_string(&mapped)
            .unwrap()
            .contains("raw-marker-")
    );
    assert!(!format!("{mapped:?}").contains("raw-marker-"));

    // A typed refusal classified as Denied emits an event; it must carry the sentence, not the diagnostic.
    let mut sub = core.subscribe(None);
    let busy = RpcError::Remote {
        method: "turn/interrupt".to_owned(),
        error: serde_json::from_value(
            json!({"code":"conflict", "message":raw_text, "data":{"harnessCode":"session_busy"}}),
        )
        .unwrap(),
    };
    let denied = CoreError::from_rpc("turn/interrupt", &busy);
    assert_eq!(denied.code, ErrorCode::Denied);
    {
        let _capture = tracing::subscriber::set_default(logs.clone());
        core.note_failure(Origin::DebugApi, "interruptTurn", &denied);
    }
    assert!(!logs.0.lock().unwrap().contains("raw-marker-"));
    assert!(
        !serde_json::to_string(&denied)
            .unwrap()
            .contains("raw-marker-")
    );
    assert!(!format!("{denied:?}").contains("raw-marker-"));
    let reason = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match sub.next().await {
                Some(crate::CoreEvent::Refused { reason, .. }) => break reason,
                Some(_) => {}
                None => panic!("event stream ended"),
            }
        }
    })
    .await
    .expect("refusal event");
    assert_eq!(reason, CHAT);
    core.shutdown().await;
}

#[tokio::test]
async fn stable_stop_log_codes_are_bounded() {
    let core = crate::offline_core::start("stable-stop-codes").await;
    let logs = Logs::default();
    // These are stable Core reasons too, not just protocol enum values.
    for code in ["sessionHeld", "notInstalled", "stopped"] {
        let stable_logs = Logs::default();
        let stable =
            CoreError::from_rpc("turn/interrupt", &remote("turn/interrupt", code, "refused"));
        {
            let _capture = tracing::subscriber::set_default(stable_logs.clone());
            core.note_failure(Origin::DebugApi, "interruptTurn", &stable);
        }
        assert!(
            stable_logs.0.lock().unwrap().contains(code),
            "stable code {code} missing from the log"
        );
    }
    let unknown_code = format!("unknown-marker-{}", "x".repeat(1000));
    let unknown = CoreError::from_rpc(
        "turn/interrupt",
        &remote("turn/interrupt", &unknown_code, "refused"),
    );
    {
        let _capture = tracing::subscriber::set_default(logs.clone());
        core.note_failure(Origin::DebugApi, "interruptTurn", &unknown);
    }
    let log = logs.0.lock().unwrap().clone();
    assert!(
        !log.contains("unknown-marker-"),
        "unknown code leaked: {log}"
    );
    assert!(log.contains("unknown"));
    assert_eq!(unknown.server_code.as_deref(), Some(unknown_code.as_str()));
    let unrelated_logs = Logs::default();
    let unrelated = CoreError::from_rpc(
        "config/write",
        &remote("config/write", &unknown_code, "refused"),
    );
    {
        let _capture = tracing::subscriber::set_default(unrelated_logs.clone());
        core.note_failure(Origin::DebugApi, "call", &unrelated);
    }
    assert!(!unrelated_logs.0.lock().unwrap().contains("server_code"));
    core.shutdown().await;
}

type Seen = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// Answers every request of the core's in-memory Vibe peer with `answer(method)`: `Ok(result)` or `Err((code, message))`.
/// The methods it saw are collected in `Seen`; the caller aborts the task when it is done.
fn serve(
    server: tokio::io::DuplexStream,
    answer: impl Fn(&str) -> Result<Value, (&'static str, &'static str)> + Send + 'static,
) -> (tokio::task::JoinHandle<()>, Seen) {
    let seen = Seen::default();
    let record = std::sync::Arc::clone(&seen);
    let task = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            let method = request["method"].as_str().unwrap().to_owned();
            let reply = match answer(&method) {
                Ok(result) => json!({"jsonrpc":"2.0","id":request["id"],"result":result}),
                Err((code, message)) => json!({"jsonrpc":"2.0","id":request["id"],
                    "error":{"code":code,"message":message}}),
            };
            record.lock().unwrap().push(method);
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    (task, seen)
}

async fn running_chat(name: &str, children: Value) -> (crate::Core, tokio::io::DuplexStream) {
    let core = crate::offline_core::start(name).await;
    let state = json!({"session":{"id":"chat-a","harness":"unified","createdAt":1,"bumpedAt":1,
        "status":{"type":"running","activeTurnId":"turn-a"}},"eventId":0,
        "turns":[{"id":"turn-a","status":"in_progress"}],"history":[],"childSessions":children});
    let _ = core
        .shared
        .store
        .load(state, vw_session::LoadKind::New)
        .unwrap();
    let (client, server) = tokio::io::duplex(16384);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer("chat-a", conn, (0, 1));
    (core, server)
}

fn command(value: Value) -> crate::Command {
    serde_json::from_value(value).unwrap()
}

/// The window's Stop button (and a Debug API client) send `interruptTurn`; Vibe refuses it.
#[tokio::test]
async fn the_interrupt_command_returns_the_chat_sentence_when_vibe_refuses() {
    let (core, server) = running_chat("stop-refused-command", json!([])).await;
    let (peer, seen) = serve(server, |method| match method {
        "turn/interrupt" => Err(("internal_error", "interrupt failed inside Vibe")),
        _ => Err(("not_found", "unexpected request in this fixture")),
    });
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        core.execute(
            Origin::Ui,
            command(json!({"type":"interruptTurn","sessionId":"chat-a","expectedTurnId":"turn-a"})),
        ),
    )
    .await
    .expect("the command answered")
    .unwrap_err();
    assert_eq!(error.message, CHAT);
    assert_eq!(error.code, ErrorCode::ServerError);
    assert_eq!(error.server_code.as_deref(), Some("internal_error"));
    assert_eq!(*seen.lock().unwrap(), ["turn/interrupt"]);
    peer.abort();
    core.shutdown().await;
}

/// `stopSession` (a Stop with no turn id, or one that closes the chat) refused at its interrupt.
#[tokio::test]
async fn the_stop_session_command_returns_the_chat_sentence_when_vibe_refuses() {
    let (core, server) = running_chat("stop-refused-session", json!([])).await;
    let (peer, seen) = serve(server, |method| match method {
        "turn/interrupt" => Err(("internal_error", "interrupt failed inside Vibe")),
        _ => Err(("not_found", "unexpected request in this fixture")),
    });
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        core.execute(
            Origin::Ui,
            command(json!({"type":"stopSession","sessionId":"chat-a"})),
        ),
    )
    .await
    .expect("the command answered")
    .unwrap_err();
    assert_eq!(error.message, CHAT);
    assert_eq!(error.server_code.as_deref(), Some("internal_error"));
    assert_eq!(*seen.lock().unwrap(), ["turn/interrupt"]);
    peer.abort();
    core.shutdown().await;
}

fn with_blocked_child() -> Value {
    json!([{"id":"child","status":{"type":"blocked"}}])
}

/// The parent's Stop asks Vibe to interrupt its sub-chats; Vibe refuses.
#[tokio::test]
async fn a_refused_subagent_interrupt_returns_the_subagent_sentence() {
    let (core, server) = running_chat("stop-refused-subagents", with_blocked_child()).await;
    let (peer, seen) = serve(server, |method| match method {
        "session/subagents/interrupt" => Err(("internal_error", "subagent interrupt failed")),
        _ => Err(("not_found", "unexpected request in this fixture")),
    });
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        crate::stop_tree::descendants(&core.shared, "chat-a"),
    )
    .await
    .expect("the stop answered")
    .unwrap_err();
    assert_eq!(error.message, SUBAGENT);
    assert_eq!(error.code, ErrorCode::ServerError);
    assert_eq!(error.server_code.as_deref(), Some("internal_error"));
    assert_eq!(*seen.lock().unwrap(), ["session/subagents/interrupt"]);
    peer.abort();
    core.shutdown().await;
}

/// Vibe answers, but its typed outcome for a sub-chat is `failed`.
#[tokio::test]
async fn a_failed_subagent_outcome_returns_the_subagent_sentence() {
    let (core, server) = running_chat("stop-failed-outcome", with_blocked_child()).await;
    let (peer, seen) = serve(server, |method| match method {
        "session/subagents/interrupt" => {
            Ok(json!({"results":[{"sessionId":"child","outcome":"failed"}]}))
        }
        _ => Err(("not_found", "unexpected request in this fixture")),
    });
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        crate::stop_tree::descendants(&core.shared, "chat-a"),
    )
    .await
    .expect("the stop answered")
    .unwrap_err();
    assert_eq!(error.message, SUBAGENT);
    assert_eq!(error.code, ErrorCode::Internal);
    assert_eq!(error.method.as_deref(), Some("session/subagents/interrupt"));
    assert_eq!(*seen.lock().unwrap(), ["session/subagents/interrupt"]);
    peer.abort();
    core.shutdown().await;
}
