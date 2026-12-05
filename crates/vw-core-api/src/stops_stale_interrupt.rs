//! Preflight for turn-specific interrupts and steers. A stale turn id cannot settle a live approval, and a steer
//! that does not reach the chat's running turn opens, interrupts and sends nothing.
//! Depends on: Stop chat state, native callback book and the channel registry. Called by: dispatch and Stop admission.

use serde_json::Value;

use super::{Command, CoreError, ErrorCode, Shared};

#[cfg(test)]
pub(crate) fn test_live_turn(shared: &Shared, session: &str) -> Option<String> {
    shared.stops.chats().get(session).and_then(|chat| {
        chat.turn
            .as_ref()
            .and_then(|(turn, _, ended)| (!ended).then(|| turn.clone()))
    })
}

#[cfg(test)]
pub(crate) fn test_ended_turn(shared: &Shared, session: &str) -> Option<String> {
    shared
        .stops
        .chats()
        .get(session)
        .and_then(|chat| chat.ended.clone())
}

/// Whether Stop has proof that this apparent active turn belongs to an older producer.
pub(super) fn superseded(chat: &super::Chat, admitted: Option<u64>, turn: &str) -> bool {
    chat.turn.as_ref().is_some_and(|(id, _, _)| id == turn)
        && chat
            .turn_producer
            .is_some_and(|producer| admitted.is_some_and(|current| producer < current))
}

/// A turn-specific interrupt for a different live turn cannot be treated as the person's Stop.
/// A checked app send may have started a turn after the window captured its old turn id; that
/// recorded start remains eligible for the existing retarget path.
pub(super) fn is_stale(shared: &Shared, command: &Command) -> bool {
    let (session, expected) = match command {
        Command::InterruptTurn {
            session_id,
            expected_turn_id,
        } => (session_id.as_str(), expected_turn_id.as_str()),
        Command::Call { method, params, .. } if method == "turn/interrupt" => {
            let (Some(session), Some(expected)) = (
                params["sessionId"].as_str(),
                params["expectedTurnId"].as_str(),
            ) else {
                return false;
            };
            (session, expected)
        }
        _ => return false,
    };
    let id = shared.channels.canonical(session);
    // An owned child can have a live callback on its parent's channel without a stored
    // child view. Its latest open card still names the turn Vibe expects.
    let open_card = shared
        .gate
        .open_callbacks()
        .iter()
        .any(|card| card.session_id == id)
        || shared
            .asks
            .list()
            .iter()
            .any(|ask| ask.session.as_deref() == Some(id.as_str()));
    let mut chats = shared.stops.chats();
    let admitted = shared.store.generation_guard();
    let view = admitted.view(&id);
    let active = view
        .as_ref()
        .and_then(|view| view.state["session"]["status"]["activeTurnId"].as_str());
    if let Some(chat) = chats.get_mut(&id) {
        super::epoch::sync(chat, admitted.generation());
    }
    let chat = chats.get(&id);
    // A snapshot can still show an unproven turn that Stop knows came from the old producer.
    let active = active
        .filter(|turn| !chat.is_some_and(|chat| superseded(chat, admitted.generation(), turn)));
    let current = active
        .or_else(|| {
            chat.and_then(|chat| {
                chat.turn
                    .as_ref()
                    .filter(|(_, _, ended)| !ended)
                    .map(|(turn, _, _)| turn.as_str())
            })
        })
        .or_else(|| {
            if open_card {
                chat.and_then(|chat| {
                    chat.card_turn.as_deref().filter(|card| {
                        !chat
                            .turn
                            .as_ref()
                            .is_some_and(|(turn, _, ended)| *ended && turn == *card)
                    })
                })
            } else {
                None
            }
        });
    if current == Some(expected) {
        return false;
    }
    let may_retarget = chat.is_some_and(|chat| {
        chat.started.as_ref().is_some_and(|(turn, checked)| {
            if *checked != chat.generation || active.is_some_and(|active| active != turn.as_str()) {
                return false;
            }
            view.as_ref().is_none_or(|view| {
                view.state["turns"].as_array().is_none_or(|turns| {
                    turns
                        .iter()
                        .position(|entry| entry["id"] == turn.as_str())
                        .is_none_or(|position| {
                            position + 1 == turns.len()
                                && turns[position]["status"] == "in_progress"
                        })
                })
            })
        })
    });
    !may_retarget && (view.is_some() || current.is_some())
}

/// Validate raw interrupts and reject stale turns before any local Stop or card settlement.
pub(crate) fn error(shared: &Shared, command: &Command) -> Option<CoreError> {
    if let Command::Call { method, params, .. } = command
        && method == "turn/interrupt"
        && let Err(error) = shared.gate.check(method, params, None)
    {
        return Some(CoreError::from_gate(method, &error));
    }
    is_stale(shared, command).then(|| {
        cancel_held_send(shared, command);
        let mut error = CoreError::new(
            ErrorCode::ServerError,
            "The turn to stop is no longer active.",
        )
        .with_method("turn/interrupt");
        error.server_code = Some("conflict".into());
        error
    })
}

/// A stale Stop still cancels this chat's waiting Send, without becoming a runtime Stop.
/// The existing model controller cancels only Holding resumes; live requests and asks stay untouched.
fn cancel_held_send(shared: &Shared, command: &Command) {
    let (session, expected) = match command {
        Command::InterruptTurn {
            session_id,
            expected_turn_id,
        } => (session_id.as_str(), expected_turn_id.as_str()),
        Command::Call { method, params, .. } if method == "turn/interrupt" => {
            let (Some(session), Some(expected)) = (
                params["sessionId"].as_str(),
                params["expectedTurnId"].as_str(),
            ) else {
                return;
            };
            (session, expected)
        }
        _ => return,
    };
    let id = shared.channels.canonical(session);
    // The read drops its guards before cancellation; another turn may be published then.
    // Only a still-Holding resume that predates this Stop is cancelled. Open/live requests
    // remain untouched, so this does not extend the Stop/store lock order into the proxy.
    if running_turn(shared, &id)
        .as_deref()
        .is_none_or(|turn| turn == expected)
        && let Some(requests) = &shared.model_requests
    {
        requests.stop(&id);
    }
}

/// The turn the core's own facts show this chat running, read the way `is_stale` reads it: from the producer
/// generation the store has admitted, so a turn Stop knows came from an older producer is not running, and a card
/// whose turn already ended does not name one.
fn running_turn(shared: &Shared, id: &str) -> Option<String> {
    let open_card = shared
        .gate
        .open_callbacks()
        .iter()
        .any(|card| card.session_id == id)
        || shared
            .asks
            .list()
            .iter()
            .any(|ask| ask.session.as_deref() == Some(id));
    let mut chats = shared.stops.chats();
    let admitted = shared.store.generation_guard();
    let view = admitted.view(id);
    let active = view
        .as_ref()
        .and_then(|view| view.state["session"]["status"]["activeTurnId"].as_str());
    if let Some(chat) = chats.get_mut(id) {
        super::epoch::sync(chat, admitted.generation());
    }
    let chat = chats.get(id);
    let active = active
        .filter(|turn| !chat.is_some_and(|chat| superseded(chat, admitted.generation(), turn)));
    active
        .or_else(|| {
            chat.and_then(|chat| {
                chat.turn
                    .as_ref()
                    .filter(|(_, _, ended)| !ended)
                    .map(|(turn, _, _)| turn.as_str())
            })
        })
        .or_else(|| {
            if open_card {
                chat.and_then(|chat| {
                    chat.card_turn.as_deref().filter(|card| {
                        !chat
                            .turn
                            .as_ref()
                            .is_some_and(|(turn, _, ended)| *ended && turn == *card)
                    })
                })
            } else {
                None
            }
        })
        .map(str::to_owned)
}

/// Whether a steer naming `expected` cannot reach the turn this chat is running: the chat has no live channel of
/// the current server generation (a reopen would be needed, and it interrupts the old turn), or its running turn
/// is another one, or it runs none. A chat the core knows nothing about is refused too. There is no retarget, as
/// for an interrupt: a steer belongs to the turn it names.
fn steer_is_stale(shared: &Shared, session: &str, expected: &str) -> bool {
    let id = shared.channels.canonical(session);
    if shared.channels.key_of(&id).is_none() {
        return true;
    }
    running_turn(shared, &id).as_deref() != Some(expected)
}

pub(crate) fn stale_steer() -> CoreError {
    // The answer the window already handles (`stale_turn`: the turn ended before the steer arrived).
    let mut error = CoreError::new(
        ErrorCode::ServerError,
        "The turn to steer is no longer active.",
    )
    .with_method("turn/steer");
    error.server_code = Some("stale_turn".into());
    error
}

/// A steer keeps the channel and turn it was admitted against, even if a later channel
/// happens to publish that same turn. Revalidation is a snapshot, not an atomic write fence.
pub(crate) struct SteerAdmission {
    session: String,
    turn: String,
    channel: crate::channels::ChannelKey,
}

impl SteerAdmission {
    pub(crate) fn capture(
        shared: &Shared,
        method: &str,
        params: &Value,
    ) -> Result<Option<Self>, CoreError> {
        if method != "turn/steer" {
            return Ok(None);
        }
        let (Some(session), Some(turn)) = (
            params["sessionId"].as_str(),
            params["expectedTurnId"].as_str(),
        ) else {
            return Ok(None); // The gate retains its existing malformed-input refusal.
        };
        let session = shared.channels.canonical(session);
        let channel = shared.channels.key_of(&session).ok_or_else(stale_steer)?;
        let captured = Self {
            session,
            turn: turn.to_owned(),
            channel,
        };
        captured.check(shared)?;
        Ok(Some(captured))
    }

    pub(crate) fn check(&self, shared: &Shared) -> Result<(), CoreError> {
        if shared.channels.canonical(&self.session) != self.session
            || shared.channels.key_of(&self.session) != Some(self.channel)
            || running_turn(shared, &self.session).as_deref() != Some(self.turn.as_str())
        {
            return Err(stale_steer());
        }
        Ok(())
    }
}

/// The typed `SteerTurn` and a raw `turn/steer` call, refused before the core opens, interrupts or sends anything
/// for them. A raw call without its two ids is left to the gate's own shape refusal.
pub(crate) fn steer_error(shared: &Shared, command: &Command) -> Option<CoreError> {
    match command {
        Command::SteerTurn {
            session_id,
            expected_turn_id,
            ..
        } => steer_is_stale(shared, session_id, expected_turn_id).then(stale_steer),
        Command::Call { method, params, .. } => steer_params_error(shared, method, params),
        _ => None,
    }
}

/// The same check on a forwarded request's own method and params, run again right before the send: the turn can
/// end while the request waits for its locks, a reopen or the model work.
pub(crate) fn steer_params_error(
    shared: &Shared,
    method: &str,
    params: &Value,
) -> Option<CoreError> {
    if method != "turn/steer" {
        return None;
    }
    let (session, expected) = (
        params["sessionId"].as_str()?,
        params["expectedTurnId"].as_str()?,
    );
    steer_is_stale(shared, session, expected).then(stale_steer)
}

#[cfg(all(test, unix))]
#[path = "steer_stale_tests.rs"]
mod tests;
