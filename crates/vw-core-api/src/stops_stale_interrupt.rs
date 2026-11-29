//! Preflight for turn-specific interrupts. A stale turn id cannot settle a live approval.
//! Depends on: Stop chat state and native callback book. Called by: dispatch and Stop admission.

use super::{Command, CoreError, ErrorCode, Shared};

/// The turn the store shows this chat running.
pub(super) fn active_turn(shared: &Shared, id: &str) -> Option<String> {
    shared.store.view(id).and_then(|view| {
        view.state["session"]["status"]["activeTurnId"]
            .as_str()
            .map(str::to_owned)
    })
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
    let view = shared.store.view(&id);
    let active = view
        .as_ref()
        .and_then(|view| view.state["session"]["status"]["activeTurnId"].as_str());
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
    let chats = shared.stops.chats();
    let chat = chats.get(&id);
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
                chat.and_then(|chat| chat.card_turn.as_deref())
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
        let mut error = CoreError::new(
            ErrorCode::ServerError,
            "The turn to stop is no longer active.",
        )
        .with_method("turn/interrupt");
        error.server_code = Some("conflict".into());
        error
    })
}
