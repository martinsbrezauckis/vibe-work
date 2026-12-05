//! Stop ownership and native callback cancellation. Uses childSessions and the live callback channel, never a
//! fork's parentSessionId. Called by stops/dispatch; Vibe owns child runtimes on the parent's channel.
use crate::{core::Shared, error::CoreError};
use serde_json::json;

mod command_exit;
pub(crate) use command_exit::ShellStopReceipt;
use command_exit::{
    cancel_captured_cards, cancel_cards_with_receipt, cards_for_stop, is_shell_unconfirmed,
};
use std::collections::BTreeSet;
mod lease_release;
use lease_release::{close_stopped_root, release_unconfirmed};
use std::time::Duration;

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
    if cached_owned(shared, id) {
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

fn cached_owned(shared: &Shared, id: &str) -> bool {
    shared.store.views().iter().any(|view| {
        view.session_id != id
            && family(shared, &view.session_id)
                .iter()
                .any(|child| child == id)
    })
}

fn child_refusal(method: &str) -> CoreError {
    CoreError::new(
        crate::ErrorCode::Denied,
        "Subagent chats are controlled by their parent chat.",
    )
    .with_method(method)
}

/// Authority retained across retry/resume waits. Checks release their locks before
/// polling recovery or taking a model hold; this is revalidation, not an atomic admission.
pub(crate) struct ResumeAdmission {
    id: String,
    channel: Option<crate::channels::ChannelKey>,
    ticket: crate::stops::ResumeTicket,
    detached_retry: bool,
}

impl ResumeAdmission {
    pub(crate) fn capture(shared: &Shared, id: &str) -> Self {
        let id = shared.channels.canonical(id);
        Self {
            channel: shared.channels.key_of(&id),
            ticket: crate::stops::resume_ticket(shared, &id),
            id,
            detached_retry: false,
        }
    }

    /// Only a registered `RetryReopen` of a detached stuck chat can wait out the old producer.
    pub(crate) fn capture_retry(shared: &Shared, id: &str) -> Self {
        let mut admission = Self::capture(shared, id);
        admission.detached_retry =
            admission.channel.is_none() && shared.stuck.is_stuck(&admission.id);
        admission
    }

    pub(crate) async fn check(&self, shared: &Shared, method: &str) -> Result<(), CoreError> {
        if owned(shared, &self.id).await? {
            return Err(child_refusal(method));
        }
        self.revalidate(shared, method)
    }

    /// Validate the original ticket after deliberately refreshing this chat's channel.
    pub(crate) fn check_epoch(&self, shared: &Shared, method: &str) -> Result<(), CoreError> {
        self.check_identity(shared, method)?;
        if !self
            .ticket
            .still_current(&crate::stops::resume_ticket(shared, &self.id))
        {
            return Err(resume_stopped(method));
        }
        Ok(())
    }

    /// End the retirement allowance before taking a model hold, with the original Stop intact.
    pub(crate) fn pin_retry_producer(
        &mut self,
        shared: &Shared,
        method: &str,
    ) -> Result<(), CoreError> {
        if self.detached_retry {
            let current = crate::stops::resume_ticket(shared, &self.id);
            self.check_detached_retry(shared, method, &current)?;
            self.ticket = current;
            self.detached_retry = false;
        }
        self.revalidate(shared, method)
    }

    fn check_identity(&self, shared: &Shared, method: &str) -> Result<(), CoreError> {
        if cached_owned(shared, &self.id) {
            return Err(child_refusal(method));
        }
        if shared.channels.canonical(&self.id) != self.id {
            return Err(resume_stopped(method));
        }
        Ok(())
    }

    fn check_detached_retry(
        &self,
        shared: &Shared,
        method: &str,
        current: &crate::stops::ResumeTicket,
    ) -> Result<(), CoreError> {
        self.check_identity(shared, method)?;
        if shared.channels.key_of(&self.id).is_some()
            || !shared.stuck.is_stuck(&self.id)
            || !self.ticket.same_person_stop(current)
        {
            return Err(resume_stopped(method));
        }
        Ok(())
    }

    fn revalidate(&self, shared: &Shared, method: &str) -> Result<(), CoreError> {
        if self.detached_retry {
            let current = crate::stops::resume_ticket(shared, &self.id);
            return self.check_detached_retry(shared, method, &current);
        }
        self.check_epoch(shared, method)?;
        if shared.channels.key_of(&self.id) != self.channel {
            return Err(resume_stopped(method));
        }
        Ok(())
    }

    /// Preparation and restore have internal waits before publishing their state. Check
    /// before every resumed poll, including the poll that can publish that state.
    pub(crate) async fn during<F: std::future::Future>(
        &self,
        shared: &Shared,
        method: &str,
        work: F,
    ) -> Result<F::Output, CoreError> {
        tokio::pin!(work);
        std::future::poll_fn(|cx| {
            if let Err(error) = self.revalidate(shared, method) {
                return std::task::Poll::Ready(Err(error));
            }
            work.as_mut().poll(cx).map(Ok)
        })
        .await
    }
}

fn resume_stopped(method: &str) -> CoreError {
    CoreError::from_gate(
        method,
        &vw_gate::GateError::Denied {
            method: method.to_owned(),
            reason: vw_gate::DenyReason::Stopped,
        },
    )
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
        && (method == "session/resume" || !shared.channels.has_channel(id))
    {
        ResumeAdmission::capture(shared, id)
            .check(shared, method)
            .await?;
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
    cancel_cards_with_receipt(shared, ids).await.approval
}

/// Stop the owned descendants while their root channel still exists. It must happen before closing the root.
pub(crate) async fn descendants(
    shared: &Shared,
    session: &str,
) -> Result<ShellStopReceipt, CoreError> {
    const METHOD: &str = "session/subagents/interrupt";
    let ids = family(shared, session);
    // A child may be waiting on its native card. Settle that callback on the parent's channel
    // before asking Vibe to interrupt the family, or the interrupt can wait on the held answer.
    let cards = Box::pin(cancel_cards_with_receipt(shared, &ids)).await;
    if ids.len() <= 1 || !shared.channels.has_channel(session) {
        let stopped = if ids.len() == 1 {
            cards.shell_stopped
        } else {
            ShellStopReceipt::None
        };
        return cards.shell_unconfirmed.map_or(Ok(stopped), Err);
    }
    let family = shared
        .gate
        .call(
            METHOD,
            json!({"sessionId":session,"reason":"Stopped by the user"}),
            None,
        )
        .await;
    if let Some(error) = cards.shell_unconfirmed {
        return Err(error);
    }
    let reply = family.map_err(|error| CoreError::from_gate(METHOD, &error))?;
    if reply.result["results"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|result| result["outcome"] == "failed")
    {
        return Err(CoreError::new(
            crate::ErrorCode::Internal,
            vw_vocabulary::texts::STOP_SUBAGENT_NOT_CONFIRMED,
        )
        .with_method(METHOD));
    }
    Ok(cards
        .shell_stopped
        .combine(ShellStopReceipt::from_result(&reply.result)))
}

/// Interrupt a child without trying to resume a separately owned session.
pub(crate) async fn child(shared: &Shared, session: &str) -> Result<ShellStopReceipt, CoreError> {
    let ids = family(shared, session);
    let cards = cancel_cards_with_receipt(shared, &ids).await;
    if let Some(error) = cards.shell_unconfirmed {
        return Err(error);
    }
    if cards.approval {
        return Ok(cards.shell_stopped);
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
        return interrupt_finished(result);
    }
    Ok(ShellStopReceipt::None)
}

/// The Stop command, serialized with app sends before closing the root channel.
pub(crate) async fn stop(
    core: &crate::Core,
    session: &str,
) -> Result<crate::CommandResult, CoreError> {
    let ((), command_stopped) =
        Box::pin(stop_with_receipt(core, session, std::future::ready(Ok(())))).await?;
    let mut result = json!({"stopped":true});
    command_stopped.write_to(&mut result);
    Ok(crate::CommandResult::Reply {
        result,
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
    Box::pin(stop_with_receipt(core, session, answer))
        .await
        .map(|(answered, _)| answered)
}

async fn stop_with_receipt<T>(
    core: &crate::Core,
    session: &str,
    answer: impl std::future::Future<Output = Result<T, CoreError>>,
) -> Result<(T, ShellStopReceipt), CoreError> {
    let shared = &core.shared;
    // A chat channel can be gone while its native lease is still held. Capture the process
    // now in that case too; a fallback must never select a replacement after awaiting Stop.
    let recovery = shared
        .channels
        .bound(&shared.channels.canonical(session))
        .or_else(|| shared.supervisor.current());
    if owner(shared, session).is_some() {
        let shell_stopped = child(shared, session).await?;
        answer.await.map(|answered| (answered, shell_stopped))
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
        let mut shell_stopped = ShellStopReceipt::None;
        let mut shell_unconfirmed = None;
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
            match interrupt_finished(result) {
                Ok(ended) => shell_stopped = ended,
                Err(error) if is_shell_unconfirmed(&error) => shell_unconfirmed = Some(error),
                Err(error) => return Err(error),
            }
        }
        let answered = answer.await;
        // A failed callback delivery still stops the tree; its reservation records the unconfirmed answer.
        match descendants(shared, &canonical).await {
            Ok(ended) => shell_stopped = shell_stopped.combine(ended),
            Err(error) if is_shell_unconfirmed(&error) => shell_unconfirmed = Some(error),
            Err(error) => {
                if answered.is_err() {
                    warn_release_unconfirmed(shared, &canonical);
                }
                return answered.and(Err(shell_unconfirmed.unwrap_or(error)));
            }
        }
        let release = Box::pin(close_stopped_root(
            shared,
            &canonical,
            had_channel,
            answered.is_ok(),
            !compacting,
        ))
        .await;
        if release.is_err() {
            if answered.is_ok() && shell_unconfirmed.is_none() {
                return Err(stop_restart(recovery.as_ref()));
            }
            warn_release_unconfirmed(shared, &canonical);
        }
        answered.and_then(|outcome| shell_unconfirmed.map_or(Ok((outcome, shell_stopped)), Err))
    }
}

fn warn_release_unconfirmed(shared: &Shared, session: &str) {
    shared.emit(crate::CoreEvent::Change {
        change: crate::SessionChange::Notice {
            session_id: Some(session.to_owned()),
            method: "warning".to_owned(),
            params: json!({"warning": {
                "code": "session_release_unconfirmed",
                "message": release_unconfirmed().message
            }}),
        },
        generation: None,
    });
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
fn interrupt_finished(
    result: Result<vw_gate::Reply, vw_gate::GateError>,
) -> Result<ShellStopReceipt, CoreError> {
    match result {
        Ok(reply) if reply.result["accepted"] == true => {
            Ok(ShellStopReceipt::from_result(&reply.result))
        }
        Ok(_) => Ok(ShellStopReceipt::None),
        Err(vw_gate::GateError::Transport(vw_rpc::RpcError::Remote { error, .. }))
            if error.code == vw_protocol::ProtocolErrorCode::Conflict
                && error.message == "No active turn" =>
        {
            Ok(ShellStopReceipt::None)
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
        let cards = cards_for_stop(shared, &family(shared, id));
        let reply = shared
            .gate
            .call(method, params.clone(), None)
            .await
            .map_err(|e| CoreError::from_gate(method, &e))?;
        // The exact-turn reply is the command receipt. Settle only the cards already present
        // when this interrupt was sent. The existing Stop fence handles later cards.
        Box::pin(cancel_captured_cards(shared, cards)).await;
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
