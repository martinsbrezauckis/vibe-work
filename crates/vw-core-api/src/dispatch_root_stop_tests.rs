//! The ordinary root interrupt keeps the native shell receipt and scopes descendant Stop to the same root.
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::{Command, CommandResult, CoreError, CoreEvent, ErrorCode, Origin, SessionChange};

const ROOT_CALL: &str = "turn/interrupt";
const FAMILY_CALL: &str = "session/subagents/interrupt";

struct StopOutcome {
    result: Result<Value, CoreError>,
    methods: Vec<String>,
    warnings: Vec<(Option<String>, Value)>,
    new_turn_still_fenced: bool,
    notices: StopNotices,
}

#[derive(Debug)]
struct StopNotices {
    reconnect: Option<Value>,
    store_lag: Option<Value>,
    core_lag: Option<Value>,
    read: Option<Value>,
    other_chat: Option<Value>,
    after_unrelated_child: Option<Value>,
    after_child_settles: Option<Value>,
    after_idle_child_settles: Option<Value>,
}

const NOTICE_KIND: &str = "subagent_stop_unconfirmed";
const UNCERTAIN_FAMILY: &str = r#"{"error":{"code":"conflict","message":"The command's exit could not be confirmed.","data":{"harnessCode":"shell_stop_unconfirmed"}}}"#;

fn stop_notice(state: &Value) -> Option<Value> {
    state["history"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| {
            entry["detail"]["kind"] == NOTICE_KIND
                && entry["message"] == vw_vocabulary::texts::STOP_SUBAGENT_NOT_CONFIRMED
        })
        .cloned()
}

fn notice_in_stream(events: &mut crate::CoreSubscription) -> Option<Value> {
    std::iter::from_fn(|| events.try_next()).find_map(|event| match event {
        CoreEvent::Snapshot { snapshot } => stop_notice(&snapshot.state),
        _ => None,
    })
}

async fn stop_root(turn: &str, root_reply: Value, family_reply: Value) -> StopOutcome {
    let children = json!([{"id":"child","status":{"type":"running"}}]);
    stop_root_with_children(turn, root_reply, family_reply, children, None).await
}

async fn stop_root_with_children(
    turn: &str,
    root_reply: Value,
    family_reply: Value,
    children: Value,
    uncertain_callback: Option<&str>,
) -> StopOutcome {
    let core = crate::offline_core::start_with("ordinary-root-shell-stop", |config, _| {
        config.subscriber_capacity = 2;
        config.event_capacity = 4;
    })
    .await;
    let shared = &core.shared;
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"root","status":{"type":"running","activeTurnId":"original"}},
                "eventId":0,"turns":[{"id":"original","status":"in_progress"}],"history":[],
                "childSessions":children}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let _ = shared
        .store
        .load(
            json!({"session":{"id":"independent","status":{"type":"idle"}},
            "eventId":0,"turns":[],"history":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let mut events = core.subscribe(None);
    while events.try_next().is_some() {}
    let store_lag = core.subscribe(Some("root".into()));
    let mut core_lag = core.subscribe(Some("root".into()));
    assert!(matches!(
        core_lag.try_next(),
        Some(CoreEvent::Snapshot { .. })
    ));
    let (client, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("root", conn, (0, 1));
    if let Some(session_id) = uncertain_callback {
        register_stop_callback(shared, session_id);
    }
    let (finished, completed) = tokio::sync::oneshot::channel();
    let dispatch = async {
        let result = core
            .execute(
                Origin::Ui,
                Command::InterruptTurn {
                    session_id: "root".into(),
                    expected_turn_id: turn.into(),
                },
            )
            .await
            .map(|reply| match reply {
                CommandResult::Reply { result, .. } => result,
                other => panic!("expected a forwarded Stop reply: {other:?}"),
            });
        let _ = finished.send(());
        result
    };
    let mock = serve_stop_peer(
        peer,
        completed,
        &root_reply,
        &family_reply,
        uncertain_callback,
    );
    let (result, methods) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(dispatch, mock)
    })
    .await
    .expect("root Stop did not finish");
    // Reaching a later turn is allowed to lift a positively settled Stop. Root uncertainty
    // must keep its fence even when a descendant was confirmed to have stopped.
    crate::stops::card(shared, "root", Some("later"));
    let new_turn_still_fenced = crate::stops::personally_stopped(shared, "root");
    assert!(!crate::stops::personally_stopped(shared, "independent"));
    let warnings = std::iter::from_fn(|| events.try_next())
        .filter_map(|event| match event {
            CoreEvent::Change {
                change:
                    SessionChange::Notice {
                        session_id,
                        method,
                        params,
                    },
                ..
            } if method == "warning" => Some((session_id, params["warning"].clone())),
            _ => None,
        })
        .collect();
    let notices = observe_stop_notices(&core, store_lag, core_lag).await;
    core.shutdown().await;
    StopOutcome {
        result,
        methods,
        warnings,
        new_turn_still_fenced,
        notices,
    }
}

fn register_stop_callback(shared: &crate::core::Shared, session_id: &str) {
    shared
        .gate
        .register_callback(&json!({"callback":{"id":"card","callbackId":"card",
            "sessionId":session_id,"detail":{"kind":"approval","effect":{"toolName":"file_system.bash",
            "input":{"command":"pwd"}}}}}))
        .unwrap();
    shared.channels.note_callback(session_id, "card", 1);
}

async fn serve_stop_peer(
    peer: tokio::io::DuplexStream,
    mut completed: tokio::sync::oneshot::Receiver<()>,
    root_reply: &Value,
    family_reply: &Value,
    uncertain_callback: Option<&str>,
) -> Vec<String> {
    let (read, mut write) = tokio::io::split(peer);
    let mut lines = BufReader::new(read).lines();
    let mut methods = Vec::new();
    loop {
        tokio::select! {
            biased;
            line = lines.next_line() => {
                let request: Value = serde_json::from_str(&line.unwrap().unwrap()).unwrap();
                let method = request["method"].as_str().unwrap();
                if method != "callback/result" {
                    assert_eq!(request["params"]["sessionId"], "root");
                }
                let mut response = match method {
                    ROOT_CALL => {
                        assert_eq!(request["params"]["expectedTurnId"], "original");
                        root_reply.clone()
                    }
                    FAMILY_CALL => family_reply.clone(),
                    "callback/result" => {
                        assert_eq!(request["params"]["sessionId"], uncertain_callback.unwrap());
                        assert_eq!(request["params"]["result"]["callbackId"], "card");
                        assert_eq!(request["params"]["result"]["output"]["decision"]["type"], "cancel_turn");
                        serde_json::from_str(UNCERTAIN_FAMILY).unwrap()
                    }
                    _ => panic!("unexpected Stop request {method}"),
                };
                methods.push(method.to_owned());
                response["jsonrpc"] = json!("2.0");
                response["id"] = request["id"].clone();
                write.write_all(format!("{response}\n").as_bytes()).await.unwrap();
            }
            _ = &mut completed => return methods,
        }
    }
}

async fn observe_stop_notices(
    core: &crate::Core,
    mut store_lag: crate::CoreSubscription,
    mut core_lag: crate::CoreSubscription,
) -> StopNotices {
    let shared = &core.shared;
    let read = core
        .execute(
            Origin::Ui,
            Command::ReadSession {
                session_id: "root".into(),
            },
        )
        .await
        .unwrap();
    let CommandResult::Session { snapshot, .. } = read else {
        panic!("expected a fresh session snapshot");
    };
    let reconnect = notice_in_stream(&mut core.subscribe(Some("root".into())));
    let other_chat = notice_in_stream(&mut core.subscribe(Some("independent".into())));
    for _ in 0..8 {
        shared.emit(CoreEvent::Alert {
            session_id: Some("root".into()),
            kind: crate::AlertKind::TemporaryCleanupFailed,
            message: "Overflow the live Core warning".into(),
        });
    }
    loop {
        match core_lag.try_next() {
            Some(CoreEvent::Lagged {}) => break,
            Some(CoreEvent::Snapshot { .. } | CoreEvent::SecretScan { .. }) => {}
            other => panic!("expected Core overflow before any live warning, got {other:?}"),
        }
    }
    let core_lag = notice_in_stream(&mut core_lag);
    for _ in 0..4 {
        let _ = shared.store.apply(vw_session::Notification::new(
            "warning",
            json!({"sessionId":"root","warning":{"message":"Fixture event"}}),
        ));
    }
    assert!(matches!(store_lag.try_next(), Some(CoreEvent::Lagged {})));
    let store_lag = notice_in_stream(&mut store_lag);
    let notice_after = |event_id, child_id| {
        let _ = shared.store.apply(vw_session::Notification::new(
            "session/childSessionUpdated",
            json!({"sessionId":"root", "eventId":event_id,
                "childSession":{"id":child_id,"status":{"type":"idle"}}}),
        ));
        notice_in_stream(&mut core.subscribe(Some("root".into())))
    };
    let notices = StopNotices {
        reconnect,
        store_lag,
        core_lag,
        read: stop_notice(&snapshot.state),
        other_chat,
        after_unrelated_child: notice_after(1, "other-child"),
        after_child_settles: notice_after(2, "child"),
        after_idle_child_settles: notice_after(3, "idle-child"),
    };
    if let Some(notice) = &notices.after_child_settles {
        let result = core
            .execute(
                Origin::DebugApi,
                Command::DismissSubagentStopNotice {
                    session_id: "root".into(),
                    notice_id: notice["id"].as_str().unwrap().to_owned(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(result, CommandResult::Done {}));
        assert_eq!(
            notice_in_stream(&mut core.subscribe(Some("root".into()))),
            None
        );
    }
    notices
}

fn family_receipt(outcome: &str, shell_stopped: bool) -> Value {
    json!({"result":{"results":[{"sessionId":"child","outcome":outcome}],
        "vwCommandStopped":shell_stopped}})
}

#[tokio::test]
async fn a_descendant_receipt_cannot_confirm_the_root_command_exit() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":true}}),
        family_receipt("interrupted", true),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    let error = outcome
        .result
        .expect_err("a child receipt cannot prove the root command stopped");
    assert_eq!(error.code, ErrorCode::ServerError);
    assert_eq!(error.method.as_deref(), Some(ROOT_CALL));
    assert_eq!(error.server_code.as_deref(), Some("shell_stop_unconfirmed"));
    assert_eq!(
        error.message,
        vw_vocabulary::texts::STOP_COMMAND_UNCONFIRMED
    );
    assert!(outcome.new_turn_still_fenced);
}

#[tokio::test]
async fn parent_without_a_shell_keeps_both_child_stop_receipts() {
    let root = json!({"result":{"accepted":true,"vwCommandStopped":false}});
    let children = json!([
        {"id":"child","status":{"type":"running"}},
        {"id":"sibling","status":{"type":"running"}}
    ]);
    let family = json!({"result":{
        "results":[{"sessionId":"child","outcome":"interrupted"},
                   {"sessionId":"sibling","outcome":"interrupted"}],
        "vwCommandStopped":true,"vwCommandDescendantsUnknown":true}});
    let outcome =
        stop_root_with_children("original", root.clone(), family, children.clone(), None).await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    let result = outcome
        .result
        .expect("both child command groups were confirmed");
    assert_eq!(result["vwCommandStopped"], true);
    assert_eq!(result["vwCommandDescendantsUnknown"], true);
    assert_eq!(outcome.warnings, []);
    assert!(!outcome.new_turn_still_fenced);

    let uncertain = serde_json::from_str(UNCERTAIN_FAMILY).unwrap();
    let outcome = stop_root_with_children("original", root, uncertain, children, None).await;
    let error = outcome
        .result
        .expect_err("an unconfirmed child remains uncertain");
    assert_eq!(error.server_code.as_deref(), Some("shell_stop_unconfirmed"));
    assert!(outcome.new_turn_still_fenced);
}

#[tokio::test]
async fn a_root_shell_receipt_survives_a_positive_family_receipt() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        family_receipt("interrupted", true),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    assert_eq!(outcome.result.unwrap()["vwCommandStopped"], true);
    assert_eq!(outcome.warnings, []);
}

#[tokio::test]
async fn a_group_only_family_receipt_keeps_background_uncertainty() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        json!({"result":{"results":[{"sessionId":"child","outcome":"interrupted"}],
            "vwCommandStopped":true,"vwCommandDescendantsUnknown":true}}),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    let result = outcome.result.unwrap();
    assert_eq!(result["vwCommandStopped"], true);
    assert_eq!(result["vwCommandDescendantsUnknown"], true);
    assert_eq!(outcome.warnings, []);
}

#[tokio::test]
async fn a_root_shell_receipt_survives_a_typed_uncertain_family_stop() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        json!({"error":{"code":"conflict","message":"The command's exit could not be confirmed.",
            "data":{"harnessCode":"shell_stop_unconfirmed"}}}),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    assert_eq!(outcome.result.unwrap()["vwCommandStopped"], true);
    assert_eq!(outcome.warnings.len(), 1);
    let (session, warning) = &outcome.warnings[0];
    assert_eq!(session.as_deref(), Some("root"));
    assert_eq!(warning["code"], "shell_stop_unconfirmed");
    assert_eq!(
        warning["message"],
        vw_vocabulary::texts::STOP_SUBAGENT_NOT_CONFIRMED
    );
}

#[tokio::test]
async fn an_ordinary_turn_stop_does_not_claim_a_shell_receipt() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":true}}),
        family_receipt("notRunning", false),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    let reply = outcome.result.unwrap();
    assert_eq!(reply["accepted"], true);
    assert_eq!(reply.get("vwCommandStopped"), None);
    assert_eq!(outcome.warnings, []);
    assert!(!outcome.new_turn_still_fenced);
}

#[tokio::test]
async fn an_existing_root_shell_receipt_survives_without_a_descendant_shell_exit() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        family_receipt("notRunning", false),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    assert_eq!(outcome.result.unwrap()["vwCommandStopped"], true);
}

#[tokio::test]
async fn unconfirmed_root_shell_exit_stays_typed_while_owned_descendants_are_stopped() {
    for (family_outcome, positive) in [("interrupted", true), ("failed", false)] {
        let outcome = stop_root(
            "original",
            json!({"error":{"code":"conflict","message":"The command's exit could not be confirmed.",
                "data":{"harnessCode":"shell_stop_unconfirmed"}}}),
            family_receipt(family_outcome, positive),
        )
        .await;
        let error = outcome.result.unwrap_err();
        assert_eq!(error.method.as_deref(), Some(ROOT_CALL));
        assert_eq!(error.server_code.as_deref(), Some("shell_stop_unconfirmed"));
        assert_eq!(
            error.message,
            vw_vocabulary::texts::STOP_COMMAND_UNCONFIRMED
        );
        assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
        assert!(outcome.new_turn_still_fenced);
    }
}

#[tokio::test]
async fn a_stale_or_generic_refused_root_interrupt_does_not_stop_the_family() {
    for (turn, methods) in [("old", Vec::new()), ("original", vec![ROOT_CALL])] {
        let outcome = stop_root(
            turn,
            json!({"error":{"code":"conflict","message":"The turn cannot be stopped."}}),
            family_receipt("interrupted", true),
        )
        .await;
        assert_eq!(
            outcome.result.unwrap_err().server_code.as_deref(),
            Some("conflict")
        );
        assert_eq!(outcome.methods, methods);
    }
}

#[tokio::test]
async fn a_positive_family_receipt_does_not_mark_a_root_reply_that_declined_stop() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":false}}),
        family_receipt("interrupted", true),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, FAMILY_CALL]);
    let reply = outcome.result.unwrap();
    assert_eq!(reply["accepted"], false);
    assert_eq!(reply.get("vwCommandStopped"), None);
}

async fn root_with_uncertain_family() -> StopOutcome {
    stop_root(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        serde_json::from_str(UNCERTAIN_FAMILY).unwrap(),
    )
    .await
}

#[tokio::test]
async fn child_uncertainty_is_typed_in_the_same_stop_reply() {
    let reply = root_with_uncertain_family().await.result.unwrap();
    assert_eq!(reply["vwCommandStopped"], true);
    assert_eq!(reply["vwSubagentStop"], "unconfirmed");
}

#[tokio::test]
async fn child_uncertainty_replays_to_a_reconnecting_subscriber() {
    let notices = root_with_uncertain_family().await.notices;
    assert!(notices.reconnect.is_some(), "{notices:?}");
    assert!(notices.other_chat.is_none(), "{notices:?}");
}

#[tokio::test]
async fn child_uncertainty_replays_after_subscriber_lag() {
    let notices = root_with_uncertain_family().await.notices;
    assert!(notices.store_lag.is_some(), "{notices:?}");
    assert!(notices.core_lag.is_some(), "{notices:?}");
}

#[tokio::test]
async fn child_uncertainty_survives_a_terminal_child_update() {
    let notices = root_with_uncertain_family().await.notices;
    let pending = notices.read.expect("the fresh snapshot needs the notice");
    assert_eq!(notices.after_unrelated_child.as_ref(), Some(&pending));
    assert_eq!(notices.after_child_settles, Some(pending));
}

#[tokio::test]
async fn confirmed_family_stop_has_no_replayable_notice() {
    let outcome = stop_root(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        family_receipt("interrupted", true),
    )
    .await;
    assert_eq!(outcome.result.unwrap().get("vwSubagentStop"), None);
    let notices = outcome.notices;
    assert!(
        notices.reconnect.is_none()
            && notices.store_lag.is_none()
            && notices.core_lag.is_none()
            && notices.read.is_none(),
        "{notices:?}"
    );
}

#[tokio::test]
async fn mixed_child_callback_uncertainty_survives_both_terminal_updates() {
    let outcome = stop_root_with_children(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        family_receipt("interrupted", false),
        json!([
            {"id":"idle-child","status":{"type":"idle"}},
            {"id":"child","status":{"type":"running"}}
        ]),
        Some("idle-child"),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, "callback/result", FAMILY_CALL]);
    assert_eq!(outcome.result.unwrap()["vwSubagentStop"], "unconfirmed");
    let notices = outcome.notices;
    let notice = notices.read.expect("the callback error needs a notice");
    assert_eq!(notices.after_child_settles.as_ref(), Some(&notice));
    assert_eq!(notices.after_idle_child_settles, Some(notice));
}

#[tokio::test]
async fn a_root_only_callback_error_does_not_create_a_subagent_notice() {
    let outcome = stop_root_with_children(
        "original",
        json!({"result":{"accepted":true,"vwCommandStopped":true}}),
        family_receipt("notRunning", false),
        json!([]),
        Some("root"),
    )
    .await;
    assert_eq!(outcome.methods, [ROOT_CALL, "callback/result"]);
    assert!(
        outcome.notices.read.is_none() && outcome.notices.reconnect.is_none(),
        "{:?}",
        outcome.notices
    );
    assert_eq!(outcome.warnings, []);
    let error = outcome
        .result
        .expect_err("the root callback was unconfirmed");
    assert_eq!(error.method.as_deref(), Some("callback/result"));
    assert_eq!(error.server_code.as_deref(), Some("shell_stop_unconfirmed"));
    assert!(outcome.new_turn_still_fenced);
}

#[test]
fn subagent_stop_dismissal_is_not_a_model_tool() {
    let command = Command::DismissSubagentStopNotice {
        session_id: "root".into(),
        notice_id: "notice".into(),
    };
    let payload = serde_json::to_value(command).unwrap();
    let name = payload["type"].as_str().unwrap();
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":name,"arguments":payload}});
    let input = format!("{list}\n{call}\n");
    let mut output = Vec::new();
    vw_agent_tools::mcp::serve_with_chrome(
        input.as_bytes(),
        &mut output,
        |tool: &str, _: Value| panic!("unlisted tool reached Core: {tool}"),
        true,
    )
    .unwrap();
    let replies: Vec<Value> = String::from_utf8(output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let tools = replies[0]["result"]["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == vw_agent_tools::wire::tools::RENAME_CHAT)
    );
    assert!(tools.iter().all(|tool| tool["name"] != name));
    assert_eq!(replies[1]["error"]["code"], -32602);
    assert_eq!(replies[1]["error"]["message"], "unknown tool");
    assert!(serde_json::from_value::<Origin>(json!("agent")).is_err());
}
