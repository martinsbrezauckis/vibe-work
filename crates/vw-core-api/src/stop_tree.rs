//! Stop ownership and native callback cancellation. Uses childSessions and the live callback channel, never a
//! fork's parentSessionId. Called by stops/dispatch; Vibe owns child runtimes on the parent's channel.
use crate::{core::Shared, error::CoreError};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Duration;
use vw_rpc::Inbound;

/// Cached ownership, including callbacks that arrived before their child summary.
pub(crate) fn family(shared: &Shared, root: &str) -> Vec<String> {
    let mut seen = BTreeSet::from([root.to_owned()]);
    let mut pending = vec![root.to_owned()];
    while let Some(id) = pending.pop() {
        if let Some(view) = shared.store.view(&id) {
            for child in view.state["childSessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c["id"].as_str())
            {
                if seen.insert(child.into()) {
                    pending.push(child.into());
                }
            }
        }
        for card in shared.gate.open_callbacks() {
            if shared.channels.callback_parent(&card.id).as_deref() == Some(&id)
                && seen.insert(card.session_id.clone())
            {
                pending.push(card.session_id);
            }
        }
    }
    seen.into_iter().collect()
}

/// An owned child's live root; a Branch fork has no such ownership evidence.
pub(crate) fn owner(shared: &Shared, child: &str) -> Option<String> {
    shared.store.views().into_iter().find_map(|view| {
        let root = view.state["session"]["id"].as_str()?;
        (root != child
            && shared.channels.has_channel(root)
            && family(shared, root).iter().any(|id| id == child))
        .then(|| root.to_owned())
    })
}

/// A child view is read-only: Vibe owns its runtime, even after its turn settles or the app restarts.
pub(crate) async fn owned(shared: &Shared, id: &str) -> Result<bool, CoreError> {
    if shared.store.views().iter().any(|view| {
        view.session_id != id
            && family(shared, &view.session_id)
                .iter()
                .any(|child| child == id)
    }) {
        return Ok(true);
    }
    let state = match shared.store.view(id) {
        Some(view) => view.state,
        None => shared
            .gate
            .call("session/read", json!({"sessionId":id}), None)
            .await
            .map_err(|e| crate::config_validation::from_gate(shared, "session/read", &e))?
            .result["state"]
            .clone(),
    };
    crate::session_ownership::owned_by_parent(shared, &state["session"]).await
}

/// Apply Stop generations and refuse controls before a child can be resumed or marked stuck.
pub(crate) async fn admit(
    shared: &Shared,
    method: &str,
    params: serde_json::Value,
    stop: Option<u64>,
) -> Result<serde_json::Value, CoreError> {
    let params = crate::stops::admit(shared, method, params, stop)?;
    let id = crate::routing::needs_channel(method, &params).or_else(|| {
        matches!(method, "runtime/read" | "session/resume")
            .then(|| params["sessionId"].as_str())
            .flatten()
    });
    if let Some(id) = id
        && !shared.channels.has_channel(id)
        && owned(shared, id).await?
    {
        return Err(CoreError::new(
            crate::ErrorCode::Denied,
            "Subagent chats are controlled by their parent chat.",
        )
        .with_method(method));
    }
    Ok(params)
}

/// Work on a child keeps the owning runtime alive even when the parent has finished its turn.
pub(crate) fn working(shared: &Shared, root: &str) -> bool {
    let ids = family(shared, root);
    let waiting = shared
        .gate
        .open_callbacks()
        .iter()
        .any(|card| ids.contains(&card.session_id))
        || shared.asks.list().iter().any(|ask| {
            ask.session
                .as_ref()
                .is_some_and(|id| id != root && ids.contains(id))
        });
    waiting
        || ids.iter().any(|id| {
            (id != root && crate::recovery::working(shared, id))
                || shared.store.view(id).is_some_and(|view| {
                    view.state["childSessions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|child| {
                            matches!(
                                child["status"]["type"].as_str(),
                                Some("running" | "blocked")
                            )
                        })
                })
        })
}

/// Cancels every wire callback immediately. `cancel_turn` is Vibe's supported targeted child interrupt:
/// harness `_session.py:2037-2059,2859-2871` reaches the child's active turn through the parent callback channel.
pub(crate) async fn cancel_cards(shared: &Shared, ids: &[String]) -> bool {
    let mut interrupted = false;
    for card in shared
        .gate
        .open_callbacks()
        .into_iter()
        .filter(|card| ids.contains(&card.session_id))
    {
        let output = if card.kind.as_str() == "approval" {
            json!({"type":"approval","decision":{"type":"cancel_turn"}})
        } else if card.kind.as_str() == "user_input" {
            json!({"type":"user_input","result":{"answers":[],"cancelled":true}})
        } else {
            continue;
        };
        if shared
            .gate
            .answer_callback(&card.session_id, &card.id, output)
            .await
            .is_ok()
        {
            interrupted |= card.kind.as_str() == "approval";
        }
    }
    interrupted
}

/// Stop the owned descendants while their root channel still exists. It must happen before closing the root.
pub(crate) async fn descendants(shared: &Shared, session: &str) -> Result<(), CoreError> {
    let ids = family(shared, session);
    // A child may be waiting on its native card. Settle that callback on the parent's channel
    // before asking Vibe to interrupt the family, or the interrupt can wait on the held answer.
    cancel_cards(shared, &ids).await;
    if ids.len() > 1 && shared.channels.has_channel(session) {
        const METHOD: &str = "session/subagents/interrupt";
        let reply = shared
            .gate
            .call(
                METHOD,
                json!({"sessionId":session,"reason":"Stopped by the user"}),
                None,
            )
            .await
            .map_err(|e| CoreError::from_gate(METHOD, &e))?;
        if reply.result["results"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["outcome"] == "failed")
        {
            return Err(CoreError::new(
                crate::ErrorCode::Internal,
                vw_vocabulary::texts::STOP_SUBAGENT_NOT_CONFIRMED,
            )
            .with_method(METHOD));
        }
    }
    Ok(())
}

/// Interrupt a child without trying to resume a separately owned session.
pub(crate) async fn child(shared: &Shared, session: &str) -> Result<(), CoreError> {
    let ids = family(shared, session);
    if cancel_cards(shared, &ids).await {
        return Ok(());
    }
    // Its cancellation may already have closed the callback on the pump. Read the durable/live state to confirm.
    let reply = shared
        .gate
        .call("session/read", json!({"sessionId":session}), None)
        .await
        .map_err(|e| CoreError::from_gate("session/read", &e))?;
    let state = &reply.result["state"];
    if matches!(
        state["session"]["status"]["type"].as_str(),
        Some("running" | "blocked")
    ) {
        let parent = owner(shared, session).ok_or_else(|| CoreError::not_loaded(session))?;
        let turn = state["turns"]
            .as_array()
            .and_then(|t| t.last())
            .and_then(|t| t["id"].as_str())
            .ok_or_else(|| CoreError::bad_result("session/read", "turns"))?;
        crate::stops::ends_turn(shared, session, turn);
        let _routing = shared.channels.control_child(session, &parent);
        let result = shared
            .gate
            .call(
                "turn/interrupt",
                json!({"sessionId":session,"expectedTurnId":turn}),
                None,
            )
            .await;
        interrupt_finished(result)?;
    }
    Ok(())
}

/// The Stop command, serialized with app sends before closing the root channel.
pub(crate) async fn stop(
    core: &crate::Core,
    session: &str,
) -> Result<crate::CommandResult, CoreError> {
    stop_with(core, session, std::future::ready(Ok(()))).await?;
    Ok(crate::CommandResult::Reply {
        result: json!({"stopped":true}),
        client_user_message_id: None,
        user_entry_ids: Vec::new(),
    })
}

/// The same Stop path with a reserved child answer delivered after quiescing the root. A child completion must
/// not wake the parent's wait and trigger another provider request before Stop reaches it.
pub(crate) async fn stop_with<T>(
    core: &crate::Core,
    session: &str,
    answer: impl std::future::Future<Output = Result<T, CoreError>>,
) -> Result<T, CoreError> {
    let shared = &core.shared;
    // A chat channel can be gone while its native lease is still held. Capture the process
    // now in that case too; a fallback must never select a replacement after awaiting Stop.
    let recovery = shared
        .channels
        .bound(&shared.channels.canonical(session))
        .or_else(|| shared.supervisor.current());
    if owner(shared, session).is_some() {
        child(shared, session).await?;
        answer.await
    } else {
        let canonical = shared.channels.canonical(session);
        let held = loop {
            let held = crate::dispatch_compaction::stop_lock(shared, &canonical).await;
            if held.is_some() || crate::stops::compacting(shared, &canonical) {
                break held;
            }
            // Compaction ended before its bypass was consumed. Reacquire ordinary send admission.
        };
        let had_channel = shared.channels.has_channel(&canonical);
        let compacting = held.is_none();
        let snapshot = crate::sessions::snapshot(shared, &canonical)?;
        // Quiesce the parent's turn before enumerating its children: it must not spawn a new one between the
        // subagent interrupt and channel close. Compaction keeps its close-without-waiting policy.
        if !compacting
            && let Some(turn) = snapshot.state["session"]["status"]["activeTurnId"].as_str()
        {
            // A held native guard needs its cancelled answer before an interrupt can overtake the hook. This
            // barrier is scoped to this chat; another chat's permission dialog does not hold its Stop.
            if crate::stops::had_held_ask_at_stop(shared, &canonical) {
                if !shared
                    .guard_asks
                    .wait_session_drained(&[session, &canonical], Duration::from_secs(10))
                    .await
                {
                    return Err(stop_restart(recovery.as_ref()));
                }
                // The answer still travels app -> hook process -> native runtime after leaving our guard table.
                tokio::time::sleep(crate::paused_tools::HELD_ANSWER_LEAD).await;
            }
            crate::stops::ends_turn(shared, &canonical, turn);
            let result = shared
                .gate
                .call(
                    "turn/interrupt",
                    json!({"sessionId":canonical,"expectedTurnId":turn}),
                    None,
                )
                .await;
            interrupt_finished(result)?;
        }
        let answered = answer.await;
        // A failed callback delivery still stops the tree; its reservation records the unconfirmed answer.
        descendants(shared, &canonical).await?;
        // Begin watching while the root channel can still own the native lease. A later empty snapshot could
        // also mean that Vibe's first lease scan failed, so it cannot prove release of a bound chat.
        let had_channel = had_channel || shared.channels.has_channel(&canonical);
        let receipt = if answered.is_ok() && (had_channel || shared.supervisor.current().is_some())
        {
            Some(subscribe_for_release(shared, &canonical).await)
        } else {
            None
        };
        // Native Stop can close the channel while compaction still owns the runtime. Its ACK alone does not
        // prove lease release; if the independent watch loses that proof, retire the captured runtime.
        let native_stop = if had_channel && answered.is_ok() {
            Some(
                shared
                    .gate
                    .call("session/stop", json!({"sessionId":canonical}), None)
                    .await,
            )
        } else {
            None
        };
        let closed = shared.channels.close(&canonical).await;
        let release = async {
            if let Some(result) = native_stop {
                let reply = result.map_err(|_| release_unconfirmed())?;
                if reply.result["closed"] != true {
                    return Err(CoreError::bad_result("session/stop", "closed"));
                }
            }
            if closed && receipt.is_none() {
                return Err(release_unconfirmed());
            }
            if let Some(receipt) = receipt {
                let receipt = receipt?;
                if (had_channel || closed) && !receipt.held {
                    return Err(release_unconfirmed());
                }
                wait_for_native_release(receipt, &canonical).await?;
            }
            Ok(())
        }
        .await;
        if answered.is_ok() && release.is_err() {
            return Err(stop_restart(recovery.as_ref()));
        }
        answered
    }
}

struct ReleaseWatch {
    _channel: vw_supervisor::OpenedChannel,
    events: vw_rpc::Subscription,
    held: bool,
}

/// Subscribe before closing the root channel. Vibe sends the initial snapshot in the response and publishes
/// subsequent changes only after that response, while `events` already buffers notifications.
async fn subscribe_for_release(shared: &Shared, session: &str) -> Result<ReleaseWatch, CoreError> {
    const WAIT: Duration = Duration::from_secs(10);
    let check = async {
        let channel = shared
            .supervisor
            .open_channel(WAIT)
            .await
            .map_err(|_| release_unconfirmed())?;
        let events = channel.conn.subscribe();
        let snapshot = channel
            .conn
            .request("session/lease/subscribe", json!({}))
            .await
            .map_err(|_| release_unconfirmed())?;
        let rows = snapshot["held"]
            .as_array()
            .ok_or_else(release_unconfirmed)?;
        let mut held = false;
        for row in rows {
            let id = row["sessionId"].as_str().ok_or_else(release_unconfirmed)?;
            if id == session {
                held = !row
                    .get("leaseHolder")
                    .ok_or_else(release_unconfirmed)?
                    .is_null();
                break;
            }
        }
        Ok(ReleaseWatch {
            _channel: channel,
            events,
            held,
        })
    };
    tokio::time::timeout(WAIT, check)
        .await
        .unwrap_or_else(|_| Err(release_unconfirmed()))
}

/// A channel-close ACK is insufficient. Wait for Vibe's own lease poll to report the release, then Stop can
/// report success. A failed later scan emits no false release event, and a lost stream fails closed.
async fn wait_for_native_release(mut watch: ReleaseWatch, session: &str) -> Result<(), CoreError> {
    if !watch.held {
        return Ok(());
    }
    let check = async {
        loop {
            match watch.events.recv().await {
                Some(Inbound::Notification(event))
                    if event.method == "session/lease/updated"
                        && event.params["sessionId"].as_str() == Some(session) =>
                {
                    match event.params.get("leaseHolder") {
                        Some(holder) if holder.is_null() => return Ok(()),
                        Some(_) => {}
                        None => return Err(release_unconfirmed()),
                    }
                }
                Some(Inbound::Notification(event)) if event.method == "session/lease/ended" => {
                    return Err(release_unconfirmed());
                }
                None => return Err(release_unconfirmed()),
                Some(_) => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), check)
        .await
        .unwrap_or_else(|_| Err(release_unconfirmed()))
}

fn release_unconfirmed() -> CoreError {
    CoreError::new(
        crate::ErrorCode::Timeout,
        "Vibe Work could not confirm that this chat is released yet. Try again in a moment.",
    )
}

/// Retire only the process captured before Stop awaited anything. A replacement is unrelated.
/// The supervisor owns restart; this error does not claim elapsed time or an ongoing restart.
fn stop_restart(captured: Option<&vw_rpc::Connection>) -> CoreError {
    if let Some(connection) = captured {
        connection.abort_close();
    }
    CoreError::new(
        crate::ErrorCode::ServerUnavailable,
        crate::error::STOP_UNCONFIRMED_MESSAGE,
    )
}

/// A turn may settle after the snapshot but before Vibe receives Stop. Preserve every other failure,
/// especially a stale expected id when a different turn is active.
fn interrupt_finished(result: Result<vw_gate::Reply, vw_gate::GateError>) -> Result<(), CoreError> {
    match result {
        Ok(_) => Ok(()),
        Err(vw_gate::GateError::Transport(vw_rpc::RpcError::Remote { error, .. }))
            if error.code == vw_protocol::ProtocolErrorCode::Conflict
                && error.message == "No active turn" =>
        {
            Ok(())
        }
        Err(error) => Err(CoreError::from_gate("turn/interrupt", &error)),
    }
}

/// Intercepts child interrupts before the ordinary path tries to attach the child separately.
pub(crate) async fn interrupt(
    shared: &Shared,
    method: &str,
    params: &serde_json::Value,
) -> Result<Option<vw_gate::Reply>, CoreError> {
    if method != "turn/interrupt" {
        return Ok(None);
    }
    let Some(id) = params["sessionId"].as_str() else {
        return Ok(None);
    };
    if let Some(parent) = owner(shared, id) {
        // Preserve the gate's full typed validation and Vibe's expected-turn check on raw calls too.
        let _routing = shared.channels.control_child(id, &parent);
        let reply = shared
            .gate
            .call(method, params.clone(), None)
            .await
            .map_err(|e| CoreError::from_gate(method, &e))?;
        cancel_cards(shared, &family(shared, id)).await;
        return Ok(Some(reply));
    }
    Ok(None)
}

/// [`cancel_late`] for a Vibe card entry, with its `turnId`.
pub(crate) fn cancel_late_card(
    shared: &std::sync::Arc<Shared>,
    session: &str,
    owner: &str,
    card: &serde_json::Value,
) -> bool {
    cancel_late(shared, session, owner, card["turnId"].as_str())
}

/// A native card arriving after Stop is cancelled before any surface offers an Allow. A card of a turn other than the
/// ones a settled Stop ended (`turn`, the card's `turnId`) is a new turn's and lifts that Stop first
/// (`stops::card`); a subagent's card still closes while its parent's Stop holds.
pub(crate) fn cancel_late(
    shared: &std::sync::Arc<Shared>,
    session: &str,
    owner: &str,
    turn: Option<&str>,
) -> bool {
    crate::stops::card(shared, session, turn);
    if !crate::stops::personally_stopped(shared, session)
        && !crate::stops::personally_stopped(shared, owner)
    {
        return false;
    }
    let shared = shared.clone();
    let session = session.to_owned();
    tokio::spawn(cancel_late_cards(shared, session));
    true
}

pub(crate) async fn cancel_late_cards(shared: std::sync::Arc<Shared>, session: String) {
    let _admission = shared.supervisor.admission().await;
    cancel_cards(&shared, &[session]).await;
}

#[cfg(test)]
mod wedge_message_tests {
    #[tokio::test]
    async fn recovery_fences_only_the_captured_process() {
        fn process() -> (
            vw_rpc::Multiplexer,
            vw_rpc::Connection,
            tokio::io::DuplexStream,
        ) {
            let (client, peer) = tokio::io::duplex(4096);
            let (read, write) = tokio::io::split(client);
            let mux = vw_rpc::MultiplexerBuilder::new(vw_rpc::ConnectionConfig {
                interrupt_before_close: true,
                ..Default::default()
            })
            .start(read, write);
            let connection = mux.open_channel().unwrap();
            (mux, connection, peer)
        }
        let core = crate::offline_core::start("captured-stop-process").await;
        let (old, captured, _old_peer) = process();
        let (replacement, _new_connection, _new_peer) = process();
        // The old supervisor connection may already have gone away when its Stop finishes.
        // Recovery must still act only on the snapshot it captured, never a fresh process.
        let error = super::stop_restart(Some(&captured));
        let old_fenced = old.death().is_some();
        let new_alive = replacement.death().is_none();
        core.shutdown().await;
        assert!(old_fenced, "recovery ignored the captured old process");
        assert!(
            new_alive,
            "recovery retired an unrelated replacement process"
        );
        assert_eq!(
            error.message,
            "Vibe Work could not confirm that this chat's work has ended. Check the chat when it reconnects."
        );
    }

    #[test]
    fn a_wedged_stop_reports_one_plain_recovery_sentence() {
        let report = vw_rpc::DeathReport {
            cause: vw_rpc::DeathCause::Wedged {
                method: "turn/interrupt".into(),
                id: 11,
                after: std::time::Duration::from_secs(7),
            },
            exit: None,
            stderr_tail: vec![],
        };
        let error = super::interrupt_finished(Err(vw_gate::GateError::Transport(
            vw_rpc::RpcError::ServerDead(Box::new(report)),
        )))
        .unwrap_err();
        assert_eq!(error.code, crate::ErrorCode::ServerUnavailable);
        assert_eq!(error.method.as_deref(), Some("turn/interrupt"));
        assert_eq!(
            error.message,
            "Stop took too long, so Vibe is restarting; try this chat again when it reconnects."
        );
    }
}
