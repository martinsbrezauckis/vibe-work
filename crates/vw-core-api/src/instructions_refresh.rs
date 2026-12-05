//! Switching a chat to its saved instructions: the one refresh that every route that sends work, Apply and the
//! background check share. Vibe builds a chat's instruction text once when it loads the chat, so a loaded chat can
//! only follow a save by being ended and opened again (`session/stop`, close, resume); a chat that was never used
//! is reloaded instead.
//!
//! Depends on `channels_instructions` (the numbers), `plugin_refresh` (the chat's send lock, which methods build a
//! runtime), `recovery` (quiet, attach) and the gate. Called by `plugin_refresh_lock` (before work), `instructions`
//! (Apply), `recovery` (idle check, after an attach) and `turn_start` (the last check before a send).
//! Invariants:
//! - A chat is compared by number only (`stale`): no lock file, timer or list of chats decides anything here.
//! - The refresh runs under the chat's send lock. It raises or removes the chat's number only after Vibe's own
//!   confirmation (a reload that succeeded on a chat that is still never used, or `session/stop` answering
//!   `closed: true` and the channel closed), and only for the channel it captured before the request.
//! - A chat that is working, runs a background process or holds a paused queue is never cut: the refresh reports why
//!   (`Why`) and the send is refused with that reason; the person's message is kept by the caller.
//! - After every step the chat is compared again, so a save that landed meanwhile is switched in the same call.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use vw_gate::GateError;
use vw_rpc::RpcError;
use vw_vocabulary::texts;

use crate::command::Origin;
use crate::core::{Core, Shared};
use crate::error::{CoreError, ErrorCode};

/// Longest chain of switches one call makes for a chat that gets saved again and again while it is switched.
const PASSES: usize = 8;

/// The requests that start or change agent work in a chat: the one list of this check, used before work
/// (`plugin_refresh_lock`) and at the send (`refuse_at_send`). A steer into the running turn, an answer to a card, a
/// message already in the queue and a change to a loop the chat already holds belong to work that exists already and
/// are not in this list. `loops/run` starts a loop's turn at once, so it is.
///
/// The other lists are `changes::starts_work` (the Changes baseline, skills guard and server wait) and
/// `plugin_refresh::builds_runtime`, which contains it (the started mark, plugin refresh and Developer permissions
/// check). `loops/run` is in both and therefore reaches this check too.
pub(crate) fn sends_work(method: &str) -> bool {
    crate::plugin_refresh::builds_runtime(method)
        || matches!(
            method,
            "session/turn/queue/resume"
                | "session/turn/queue/edit/save"
                | "loops/create"
                | "session/compact"
        )
}

/// The chat's loaded copy may hold older instructions than the newest save that applies to it.
pub(crate) fn stale(shared: &Shared, id: &str) -> bool {
    let id = shared.channels.canonical(id);
    let folder = shared.names.cwd_of(&shared.store, &id);
    shared
        .channels
        .instruction_stale(&id, folder.as_deref().map(Path::new))
}

/// Why a stale chat cannot be switched now. The order is the order of the reasons shown to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    /// A turn, callback, answer or subagent is active, or an unpaused queue still has items.
    Working,
    /// Nothing above is active, but a background process runs.
    Process,
    /// The queue is paused and holds a message.
    Queue,
    /// The chat is being restored, has no loaded view or changed state while it was switched.
    Other,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Self::Working => texts::SAVED_INSTRUCTIONS_WORKING,
            Self::Process => texts::SAVED_INSTRUCTIONS_PROCESS,
            Self::Queue => texts::SAVED_INSTRUCTIONS_QUEUE,
            Self::Other => texts::SAVED_INSTRUCTIONS_OTHER,
        }
    }
}

pub(crate) fn not_applied(text: &str, method: &str) -> CoreError {
    let mut error = CoreError::new(ErrorCode::ServerUnavailable, text).with_method(method);
    error.server_code = Some("instructionsNotApplied".to_owned());
    error
}

/// What a refresh left behind.
pub(crate) enum Switched {
    /// The chat follows every save that applies to it (or never needed a switch).
    Fresh,
    /// The chat has no channel and the caller did not ask for work, so nothing was opened.
    NotOpen,
    /// The chat could not be switched now.
    Busy(Why),
}

enum Finish {
    Done,
    Busy(Why),
}

/// Why the chat cannot be ended now, or `None` when it is quiet.
fn not_free(shared: &Shared, id: &str) -> Option<Why> {
    if shared.channels.is_restoring(id) {
        return Some(Why::Other);
    }
    let key = shared.channels.key_of(id);
    let Some(view) = shared.store.view(id) else {
        return Some(Why::Other);
    };
    let state = &view.state;
    let status = state
        .pointer("/session/status/type")
        .or_else(|| state.pointer("/session/status"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let holds = |pointer: &str| {
        state
            .pointer(pointer)
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
    };
    let queued = holds("/turnQueue/items");
    let paused = state.pointer("/turnQueue/paused").and_then(Value::as_bool) == Some(true);
    let gate_open = shared
        .gate
        .open_callbacks()
        .iter()
        .any(|callback| callback.session_id == id)
        || shared.gate.answering(id);
    if !matches!(status, "idle" | "failed" | "archived")
        || holds("/activeCallbacks")
        || gate_open
        || crate::stop_tree::working(shared, id)
        || (queued && !paused)
        || key.is_some_and(|key| shared.queue_returns.promotion_pending(id, key, state))
    {
        return Some(Why::Working);
    }
    let process = state
        .pointer("/backgroundProcesses")
        .and_then(Value::as_array)
        .is_some_and(|all| all.iter().any(|process| process["status"] == "running"));
    if process {
        return Some(Why::Process);
    }
    if queued {
        return Some(Why::Queue);
    }
    (crate::recovery::never_ran(shared, id)
        && !has_parent(state)
        && !shared.plugin_refresh.is_promoted(id))
    .then_some(Why::Other)
}

/// A fork may inherit a built runtime even when its own turn list is empty. Parentage alone is not proof of
/// ownership: subagents also have parents and are protected separately before a stop.
fn has_parent(state: &Value) -> bool {
    state
        .pointer("/session/parentSessionId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
}

/// Only a locally created chat with no admitted work and a complete empty-turn view is known unpromoted.
fn never_used(shared: &Shared, id: &str) -> bool {
    shared.store.view(id).is_some_and(|view| {
        let state = &view.state;
        let status = state
            .pointer("/session/status/type")
            .or_else(|| state.pointer("/session/status"))
            .and_then(Value::as_str);
        let empty = |pointer: &str| {
            state
                .pointer(pointer)
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        };
        !has_parent(state)
            && status == Some("idle")
            && state
                .pointer("/turns")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            && empty("/activeCallbacks")
            && shared.plugin_refresh.unstarted(shared, id)
    })
}

/// The last check before a send, with no await between it and the send it guards (`turn_start`): a save that landed
/// after the checks before it. `None` means the chat may be sent to. The refusal never claims which text the chat has.
pub(crate) fn refuse_at_send(shared: &Shared, method: &str, params: &Value) -> Option<GateError> {
    if !sends_work(method) {
        return None;
    }
    let id = params["sessionId"].as_str()?;
    if !stale(shared, id) {
        return None;
    }
    // Every route reaches this check after the one before work, so a chat that is stale here was saved after it. A live
    // channel without any number is a mistake of the registry and is refused as "could not reopen yet".
    let canonical = shared.channels.canonical(id);
    let text = if shared.channels.instruction_known(&canonical) {
        texts::SAVED_INSTRUCTIONS_SAVED_DURING_SEND
    } else {
        texts::SAVED_INSTRUCTIONS_OTHER
    };
    Some(GateError::Transport(RpcError::Local {
        method: method.to_owned(),
        source: Box::new(not_applied(text, method)),
    }))
}

/// Compare at the reserved outbound slot, ordered with publication of saves by the channel registry mutex.
/// Capturing the key before transport admission also refuses if that channel was replaced while capacity was awaited.
pub(crate) fn commit_check<'a>(
    shared: &'a Shared,
    method: &'a str,
    params: &'a Value,
) -> Option<vw_rpc::CommitCheck<'a>> {
    if !sends_work(method) {
        return None;
    }
    let id = params["sessionId"].as_str()?;
    let id = shared.channels.canonical(id);
    let expected = shared.channels.key_of(&id);
    Some(Box::new(move |commit| {
        let folder = shared.names.cwd_of(&shared.store, &id);
        shared
            .channels
            .instruction_commit(&id, expected, folder.as_deref().map(Path::new), commit)
            .map_err(|known| {
                let text = if known {
                    texts::SAVED_INSTRUCTIONS_SAVED_DURING_SEND
                } else {
                    texts::SAVED_INSTRUCTIONS_OTHER
                };
                RpcError::Local {
                    method: method.to_owned(),
                    source: Box::new(not_applied(text, method)),
                }
            })
    }))
}

/// `error` is the refusal of [`refuse_at_send`]:  nothing was sent, so what follows a failed send (the cleanup of a
/// failed compaction, which closes the chat's channel and rewords the error) must leave the chat and the sentence alone.
pub(crate) fn is_refusal_at_send(error: &GateError) -> bool {
    matches!(error, GateError::Transport(RpcError::Local { source, .. })
        if source
            .downcast_ref::<CoreError>()
            .is_some_and(|inner| inner.server_code.as_deref() == Some("instructionsNotApplied")))
}

/// Warn once when saved instructions are blocked by hidden queued work in an otherwise idle chat.
pub(crate) fn warn_for_pending_queue(shared: &Arc<Shared>, id: &str) {
    let Some(key) = idle_promotion_channel(shared, id) else {
        return;
    };
    if let Some(deadline) = shared.queue_returns.start_prompt_deferral(id, key) {
        let weak = Arc::downgrade(shared);
        let id = id.to_owned();
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(shared) = weak.upgrade()
                && idle_promotion_channel(&shared, &id) == Some(key)
            {
                emit_prompt_deferral(&shared, &id, key);
            }
        });
    }
    emit_prompt_deferral(shared, id, key);
}

fn idle_promotion_channel(shared: &Shared, id: &str) -> Option<crate::channels::ChannelKey> {
    let key = shared.channels.key_of(id)?;
    if !stale(shared, id) || !shared.queue_returns.had_queued_prompts(id, key) {
        return None;
    }
    let view = shared.store.view(id)?;
    let status = &view.state["session"]["status"];
    ((status["type"] == "idle" || status == "idle")
        && view.state["turnQueue"]["items"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && shared.channels.key_of(id) == Some(key)
        && shared.queue_returns.promotion_pending(id, key, &view.state))
    .then_some(key)
}

fn emit_prompt_deferral(shared: &Shared, id: &str, key: crate::channels::ChannelKey) {
    if shared.queue_returns.warn_after_deferral(id, key) && shared.channels.key_of(id) == Some(key)
    {
        shared.emit(crate::CoreEvent::Alert {
            session_id: Some(id.to_owned()),
            kind: crate::AlertKind::ReopenFailed,
            message: vw_vocabulary::texts::SAVED_INSTRUCTIONS_DEFERRED.to_owned(),
        });
    }
}

/// Opening never makes a chat's number newer: an older loaded copy that was attached is switched as soon as the
/// chat's send lock is free, also when no message follows (Try again, a saved loop, a new chat).
pub(crate) fn after_attach(shared: &Arc<Shared>, id: &str) {
    if stale(shared, id) {
        refresh_later(shared, id.to_owned());
    }
}

/// The idle check or an attach found a stale chat: switch it as soon as its send lock is free.
pub(crate) fn refresh_later(shared: &Arc<Shared>, id: String) {
    let shared = shared.clone();
    tokio::spawn(async move {
        // Deferred refresh is an RPC operation: enter admission before the chat lock. Foreground callers already
        // hold admission and must not acquire a second read behind a queued writer.
        let Ok(_admission) = crate::command_admission::read(&shared).await else {
            return;
        };
        let core = Core {
            shared: shared.clone(),
        };
        if let Err(error) = core.apply_instruction_session(Origin::Ui, &id, None).await {
            tracing::warn!(
                session_id = id,
                code = ?error.code,
                "core: saved instructions could not be applied to a quiet chat"
            );
        }
    });
}

impl Core {
    /// Switches one chat to the saved instructions under the caller's admission. The helper owns the chat's send lock,
    /// including an attach. A forwarded config reload takes that lock itself, so it is dropped there and the chat is
    /// compared again after taking it back. `work_method` is the request that wants to send work: only then may a closed
    /// chat be opened to be switched.
    pub(crate) async fn apply_instruction_session(
        &self,
        origin: Origin,
        id: &str,
        work_method: Option<&str>,
    ) -> Result<Switched, CoreError> {
        let id = self.shared.channels.canonical(id);
        let id = id.as_str();
        // The channel and the newest number read before a reload of a never-used chat.
        let mut reloaded = None;
        for _ in 0..PASSES {
            let held = self.shared.plugin_refresh.lock(id).await;
            if let Some((key, before)) = reloaded.take()
                && never_used(&self.shared, id)
            {
                self.shared.channels.instruction_raise(id, key, before);
            }
            if !stale(&self.shared, id) {
                return Ok(Switched::Fresh);
            }
            // An edit belongs to its current channel. Switching it would invalidate the edit lock; refuse
            // instead, including when the queue snapshot has not arrived or the channel is already detached.
            if work_method == Some("session/turn/queue/edit/save") {
                return Ok(Switched::Busy(
                    not_free(&self.shared, id).unwrap_or(Why::Other),
                ));
            }
            if !self.shared.channels.has_channel(id) {
                let Some(method) = work_method else {
                    return Ok(Switched::NotOpen);
                };
                // This helper runs before ordinary forward admission. Preserve its child ownership
                // refusal before an implicit attach can create a separately owned child runtime.
                if crate::stop_tree::owned(&self.shared, id).await? {
                    return Err(CoreError::new(
                        ErrorCode::Denied,
                        "Subagent chats are controlled by their parent chat.",
                    )
                    .with_method(method));
                }
                Box::pin(self.attach_session(origin, id)).await?;
                if !stale(&self.shared, id) {
                    return Ok(Switched::Fresh);
                }
            }
            if never_used(&self.shared, id) {
                let Some(key) = self.shared.channels.key_of(id) else {
                    return Ok(Switched::Busy(Why::Other));
                };
                let before = self.shared.channels.instruction_last();
                drop(held);
                Box::pin(self.forward(
                    origin,
                    "config/reload",
                    json!({"sessionId":id,"reloadRuntime":true}),
                    None,
                ))
                .await?;
                reloaded = Some((key, before));
                continue;
            }
            match self.finish_instruction_refresh(id).await? {
                Finish::Done => {}
                Finish::Busy(why) => {
                    if why == Why::Working {
                        warn_for_pending_queue(&self.shared, id);
                    }
                    return Ok(Switched::Busy(why));
                }
            }
        }
        Ok(Switched::Busy(Why::Other))
    }

    /// Before admitting new work, switch the chat or refuse the send with the reason.
    /// The caller holds admission, but releases its send lock before entering this helper.
    pub(crate) async fn refresh_instructions_before_work(
        &self,
        id: &str,
        method: &str,
    ) -> Result<(), CoreError> {
        match self
            .apply_instruction_session(Origin::Ui, id, Some(method))
            .await?
        {
            Switched::Fresh => Ok(()),
            Switched::NotOpen => Err(not_applied(Why::Other.text(), method)),
            Switched::Busy(why) => Err(not_applied(why.text(), method)),
        }
    }

    /// The caller holds admission and the chat's send lock. Ends the loaded copy: Vibe's own stop (it must answer
    /// `closed: true`), then the app closes the channel; only then is the chat's number removed. A chat with saved loops
    /// is opened again at once, because a saved loop authorizes its future turns.
    async fn finish_instruction_refresh(&self, id: &str) -> Result<Finish, CoreError> {
        let channels = &self.shared.channels;
        let Some(key) = channels.key_of(id) else {
            return Ok(Finish::Busy(Why::Other));
        };
        if let Some(why) = not_free(&self.shared, id) {
            return Ok(Finish::Busy(why));
        }
        // A fork and an owned subagent both name a parent; never stop a child controlled by its parent.
        if crate::stop_tree::owned(&self.shared, id).await? {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "Subagent chats are controlled by their parent chat.",
            )
            .with_method("session/stop"));
        }
        let method = "loops/list";
        let reply = self
            .shared
            .gate
            .call(method, json!({"sessionId":id}), None)
            .await
            .map_err(|error| CoreError::from_gate(method, &error))?;
        let scheduled = !reply.result["loops"]
            .as_array()
            .ok_or_else(|| {
                CoreError::new(
                    ErrorCode::Internal,
                    "The chat's saved schedules could not be read.",
                )
                .with_method(method)
            })?
            .is_empty();
        if let Some(why) = not_free(&self.shared, id) {
            return Ok(Finish::Busy(why));
        }
        if self.shared.queue_returns.had_queued_prompts(id, key) {
            let read = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                self.shared.gate.call(
                    "session/read",
                    json!({"sessionId":id,"turns":{"limit":1},"history":{"limit":1}}),
                    None,
                ),
            )
            .await;
            let Ok(Ok(reply)) = read else {
                return Ok(Finish::Busy(Why::Other));
            };
            let state = &reply.result["state"];
            if channels.key_of(id) != Some(key)
                || state["session"]["id"] != id
                || !matches!(
                    state["session"]["status"]["type"].as_str(),
                    Some("idle" | "failed" | "archived")
                )
                || state["turns"]
                    .as_array()
                    .is_none_or(|turns| turns.iter().any(|turn| turn["status"] == "in_progress"))
                || state["turnQueue"]["items"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
                || self.shared.queue_returns.promotion_pending(id, key, state)
            {
                return Ok(Finish::Busy(Why::Working));
            }
            if let Some(why) = not_free(&self.shared, id) {
                return Ok(Finish::Busy(why));
            }
        }
        let method = "session/stop";
        let reply = self
            .shared
            .gate
            .call(method, json!({"sessionId":id}), None)
            .await
            .map_err(|error| CoreError::from_gate(method, &error))?;
        if reply.result["closed"] != true {
            return Err(CoreError::bad_result(method, "closed"));
        }
        channels.close_if(id, key).await;
        channels.instruction_remove(id, key);
        if scheduled {
            Box::pin(self.attach_session(Origin::Ui, id)).await?;
        }
        Ok(Finish::Done)
    }
}

#[cfg(test)]
mod tests {
    use super::sends_work;

    /// Every request that starts or changes agent work in a chat. A new one must be added here and to the check.
    const WORK: [&str; 12] = [
        "turn/start",
        "turn/retry",
        "session/turn/enqueue",
        "session/shellCommand",
        "session/turn/queue/replace",
        // The composer supplies replacement entries when it commits an edit.
        "session/turn/queue/edit/save",
        // Cancelling releases a held queue and can start its drain.
        "session/turn/queue/edit/cancel",
        "session/context/inject",
        "session/turn/queue/resume",
        "loops/create",
        "loops/run",
        "session/compact",
    ];

    /// Requests that name a chat and are not new work: work that already runs or is already queued, a loop the
    /// chat already holds, a copy or a re-open (which carry no message), configuration, reads and control.
    const NOT_NEW_WORK: [&str; 30] = [
        "turn/steer",
        "session/turn/queue/steer",
        "callback/result",
        "turn/interrupt",
        "session/turn/queue/edit/start",
        "session/turn/queue/edit/abandon",
        "session/turn/queue/remove",
        "session/turn/queue/read",
        "loops/update",
        "loops/delete",
        "loops/clear",
        "loops/list",
        "session/start",
        "session/continue",
        "session/resume",
        "session/fork",
        "session/rewind",
        "session/history/clear",
        "session/stop",
        "session/read",
        "session/delete",
        "config/reload",
        "config/model/write",
        "session/agent/update",
        "session/approvalPolicy/update",
        "plugin/reload",
        "runtime/read",
        "narration/summarize",
        "session/backgroundProcess/stop",
        "session/subagents/interrupt",
    ];

    #[test]
    fn the_requests_that_send_work_are_exactly_the_ones_compared_before_a_send() {
        for method in WORK {
            assert!(sends_work(method), "{method} sends work");
        }
        for method in NOT_NEW_WORK {
            assert!(!sends_work(method), "{method} is not new work");
        }
    }

    #[test]
    fn every_request_that_sends_work_attaches_the_chat_so_the_switch_before_it_leaves_a_usable_chat()
     {
        for method in WORK {
            // Saving an edit refuses a stale chat before switching: switching would drop its edit lock.
            // Covered by instruction_number_tests::routes::a_stale_queued_edit_never_reopens_even_if_its_queue_snapshot_is_missing.
            if method == "session/turn/queue/edit/save" {
                continue;
            }
            let params = serde_json::json!({"sessionId":"chat"});
            assert_eq!(
                crate::routing::attaches_session(method, &params),
                Some("chat"),
                "{method} must reopen a chat that the switch closed"
            );
        }
    }
}

#[cfg(test)]
#[path = "instructions_queue_promotion_tests.rs"]
mod queue_promotion_tests;
