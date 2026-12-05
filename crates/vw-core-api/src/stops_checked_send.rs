//! Checked app sends: a continuation or turn start bound to the Stop generation it was checked under is refused
//! once the chat's Stop overtook it, and a Stop's interrupt is pointed at the turn such a send started.
//! Depends on: Stop chat state and epoch receipts, the ask book and the gate's refusals. Called by: dispatch,
//! turn start and the permission continuations.

use serde_json::{Value, json};
use vw_ask::Outcome;
use vw_gate::{DenyReason, GateError};

use super::{CoreError, ErrorCode, Shared, ends_turn, epoch, generation};

/// A card for a call checked at generation `checked` was just registered as `ask_id`: a Stop that landed in between
/// cancelled nothing (the ask did not exist yet), so the card closes now. True when it closed.
pub(crate) fn opened_after_stop(
    shared: &Shared,
    session: &str,
    checked: u64,
    ask_id: &str,
) -> bool {
    generation(shared, session) != checked
        && shared.asks.settle(
            ask_id,
            Outcome::Cancelled {
                reason: "the turn was stopped".into(),
            },
        )
}

/// The checked forward's early test: `Ok` when no generation is expected (an ordinary send) or the chat named by
/// `params` (`sessionId`) still has it; otherwise the refusal of a continuation the chat's Stop overtook (nothing is
/// sent).
pub(crate) fn still(
    shared: &Shared,
    expected: Option<u64>,
    method: &str,
    params: &Value,
) -> Result<(), CoreError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if params["sessionId"]
        .as_str()
        .map(|id| generation(shared, id))
        == Some(expected)
    {
        return Ok(());
    }
    Err(CoreError::from_gate(
        method,
        &GateError::Denied {
            method: method.to_owned(),
            reason: DenyReason::Stopped,
        },
    ))
}

/// The checked forward under the chat's send lock: the interrupt is pointed at a turn a checked send started
/// ([`retarget`]), then a continuation the chat's Stop overtook is refused ([`still`]).
pub(crate) fn admit(
    shared: &Shared,
    method: &str,
    params: Value,
    expected: Option<u64>,
) -> Result<Value, CoreError> {
    let params = retarget(shared, method, params);
    if method == "turn/interrupt"
        && let (Some(session), Some(turn)) = (
            params["sessionId"].as_str(),
            params["expectedTurnId"].as_str(),
        )
    {
        ends_turn(shared, session, turn);
    }
    still(shared, expected, method, &params)?;
    Ok(params)
}

/// [`still`] right before a gated send (`turn_start::call`, every attempt), as the gate's refusal.
pub(crate) fn sendable(
    shared: &Shared,
    expected: Option<u64>,
    method: &str,
    params: &Value,
) -> Result<(), GateError> {
    still(shared, expected, method, params).map_err(|_| GateError::Denied {
        method: method.to_owned(),
        reason: DenyReason::Stopped,
    })?;
    if let Some(error) = super::steer_params_error(shared, method, params) {
        return Err(GateError::Transport(vw_rpc::RpcError::Local {
            method: method.to_owned(),
            source: Box::new(error),
        }));
    }
    Ok(())
}

/// Whether `error` is a checked send's refusal after a Stop (nothing was sent).
pub(crate) fn refused_as_stopped(error: &CoreError) -> bool {
    error.code == ErrorCode::Denied && error.server_code.as_deref() == Some("stopped")
}

/// After a gated send of `method`: a checked `turn/start` or `turn/retry` (`expected` set) that
/// Vibe accepted started a turn a later Stop must reach; the person's own turn means the chat runs it.
///
/// The person's own message lifts their Stop also when it is queued (`session/turn/enqueue`: voice chat, and a
/// message typed while voice chat is on), so the cards of the turn it starts are not closed as late cards of the
/// stopped one. It lifts it here, when Vibe accepted it, before that turn can ask anything (a card's request can
/// reach the core before the turn's own events). It lifts only a Stop counted before the message was sent (a Stop
/// pressed while it was on its way is meant for the turn it starts), and only once the chat no longer shows the
/// stopped turn running, so a late card of that turn still closes. Any other turn lifts a Stop once that Stop has
/// settled ([`card`], [`observe`]). A subagent's own Stop stays with that subagent: the parent's message does not
/// lift it.
#[cfg(test)]
pub(crate) fn sent(
    shared: &Shared,
    expected: Option<u64>,
    at_send: u64,
    method: &str,
    params: &Value,
    result: &Value,
) {
    epoch::sent_from(shared, expected, at_send, method, params, result, None);
}

/// The turn a checked app send started, when a Stop came after that send's check; taken (one Stop reaches it).
/// A record whose turn the store already shows ended, or followed by a later turn, is dropped: its end can reach
/// the pump before the start's caller records it.
fn take_started(shared: &Shared, session: &str) -> Option<String> {
    let id = shared.channels.canonical(session);
    let mut chats = shared.stops.chats();
    let admitted = shared.store.generation_guard();
    let turns = admitted.view(&id).map(|v| v.state["turns"].clone());
    let chat = chats.get_mut(&id)?;
    epoch::sync(chat, admitted.generation());
    let (turn, checked) = chat.started.clone()?;
    let list = turns.as_ref().and_then(Value::as_array);
    let position = list.and_then(|t| t.iter().position(|x| x["id"] == turn.as_str()));
    let current = match (list, position) {
        (Some(t), Some(i)) => i + 1 == t.len() && t[i]["status"] == "in_progress",
        _ => true,
    };
    if !current || checked < chat.generation {
        chat.started = None;
    }
    (current && checked < chat.generation).then_some(turn)
}

/// `turn/interrupt` under the chat's send lock: when a checked app send started a new turn and this Stop came after
/// its check, the interrupt names that turn (the window may still name the turn that had just ended, which Vibe
/// would refuse as stale while the new turn runs on).
pub(crate) fn retarget(shared: &Shared, method: &str, mut params: Value) -> Value {
    if method != "turn/interrupt" {
        return params;
    }
    if let Some(turn) = params["sessionId"]
        .as_str()
        .and_then(|session| take_started(shared, session))
    {
        params["expectedTurnId"] = json!(turn);
    }
    params
}
