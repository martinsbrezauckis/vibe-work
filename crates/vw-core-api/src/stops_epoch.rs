//! Producer-scoped Stop receipts and replacement boundaries.
use super::{Chat, Shared, Value};
use std::collections::HashMap;

/// Lift against a family read before the admission guard was taken.
pub(super) fn lift_family(
    chats: &mut HashMap<String, Chat>,
    id: &str,
    turn: &str,
    family: Vec<String>,
) -> bool {
    let Some(chat) = chats.get(id) else {
        return false;
    };
    if !(chat.stopped_by_person && chat.settled) || chat.stopped_turns.iter().any(|t| t == turn) {
        return false;
    }
    for member in family {
        let chat = chats.entry(member.clone()).or_default();
        if member != id && chat.aimed {
            continue;
        }
        chat.stopped_by_person = false;
        chat.aimed = false;
        chat.settled = false;
    }
    true
}

/// Fold the monotonic producer floor into the existing logical ticket counter. Tickets remain
/// comparable to Stop generations, but a newly admitted producer changes the counter even before
/// the pump delivers the boundary.
pub(super) fn sync(chat: &mut Chat, current: Option<u64>) {
    if current > chat.admitted_generation {
        chat.admitted_generation = current;
        chat.generation += 1;
        if chat
            .turn_producer
            .is_some_and(|origin| current.is_some_and(|now| origin < now))
            && let Some((_, _, done)) = chat.turn.as_mut()
            && !*done
        {
            *done = true;
            chat.started = None;
        }
    }
}

/// Ends known older-producer records even if their receipt had not reached the session store.
pub(crate) fn admit_generation(shared: &Shared, generation: u64) {
    {
        let mut chats = shared.stops.chats();
        for chat in chats.values_mut() {
            sync(chat, Some(generation));
            if chat.turn_producer.is_some_and(|origin| origin < generation)
                && let Some((_, _, done)) = chat.turn.as_mut()
                && !*done
            {
                *done = true;
                chat.started = None;
            }
        }
    }
    // A prior ticket check may already have synchronized and ended the record; the boundary
    // still wakes waiters that registered before that check.
    shared.stops.ended.notify_waiters();
    shared.stops.scheduled_hook_changed.notify_waiters();
}

/// Record an accepted reply only if its producer still owns this session. The Stop lock is
/// acquired before the store guard and the guard stays held through the write: admission cannot
/// pass between the check and write. No code in that section calls back into the store.
pub(crate) fn sent_from(
    shared: &Shared,
    expected: Option<u64>,
    at_send: u64,
    method: &str,
    params: &Value,
    result: &Value,
    producer: Option<u64>,
) {
    lift_browser_stops(
        shared,
        record_sent(shared, expected, at_send, method, params, result, producer),
    );
}

/// A chat and the exact Stop generation the accepted message ended for its browser.
pub(super) type Lifted = Vec<(String, u64)>;

/// Final browser state is read and applied under one transition lock. A newer Stop wins over an
/// older delayed lift; a newer accepted lift also wins over an older delayed Stop repair.
pub(super) fn lift_browser_stops(shared: &Shared, lifted: Lifted) {
    use vw_platform::sync::LockRecover;
    for (id, observed) in lifted {
        let _transition = shared.stops.browser_transition.lock_or_recover();
        let state = shared
            .stops
            .chats()
            .get(&id)
            .map(|chat| (chat.browser_stop_generation, chat.browser_lift_generation));
        match state {
            Some((Some(_), _)) => crate::browser::stop_for_chat(shared, &id),
            Some((None, Some(current))) if current == observed => {
                crate::browser::lift_stop(shared, &id);
            }
            _ => {}
        }
    }
}

/// Records a successful reply under the Stop and store guards, returning only browser Stops
/// lifted by an accepted new `turn/start` with a turn ID.
pub(super) fn record_sent(
    shared: &Shared,
    expected: Option<u64>,
    at_send: u64,
    method: &str,
    params: &Value,
    result: &Value,
    producer: Option<u64>,
) -> Lifted {
    let Some(session) = params["sessionId"]
        .as_str()
        .filter(|_| matches!(method, "turn/start" | "turn/retry" | "session/turn/enqueue"))
    else {
        return Vec::new();
    };
    let id = shared.channels.canonical(session);
    let running = !matches!(method, "turn/start" | "turn/retry")
        && shared.store.view(&id).is_some_and(|view| {
            matches!(
                view.state["session"]["status"]["type"].as_str(),
                Some("running" | "blocked")
            )
        });
    let turn = result.pointer("/turn/id").and_then(Value::as_str);
    let terminal_in_store = method == "turn/retry"
        && turn.is_some_and(|turn| retry_terminal_in_store(shared, &id, turn));
    // This traversal reads the store; perform it before taking either lock.
    let family = if expected.is_none() {
        crate::stop_tree::family(shared, &id)
    } else {
        Vec::new()
    };
    let mut chats = shared.stops.chats();
    let guard = shared.store.generation_guard();
    let current = guard.generation();
    if producer.is_some_and(|producer| current.is_some_and(|current| producer < current)) {
        return Vec::new();
    }
    let chat = chats.entry(id.clone()).or_default();
    sync(chat, current);
    if producer.is_some_and(|producer| {
        chat.admitted_generation
            .is_some_and(|floor| producer < floor)
            || chat.turn_producer.is_some_and(|record| producer < record)
    }) {
        return Vec::new();
    }
    if method == "turn/retry"
        && turn.is_some_and(|turn| {
            terminal_in_store
                || chats.get(&id).is_some_and(|chat| {
                    chat.turn
                        .as_ref()
                        .is_some_and(|(known, _, done)| known == turn && *done)
                })
        })
    {
        return Vec::new();
    }
    let stopped_turn_ended = !running
        || chats
            .get(&id)
            .and_then(|chat| chat.turn.as_ref())
            .is_some_and(|(_, _, done)| *done);
    let stopped_before_send = chats
        .get(&id)
        .is_none_or(|chat| chat.stop_generation <= at_send);
    let browser_message = method == "turn/start"
        && turn.is_some_and(|turn| {
            chats
                .get(&id)
                .is_none_or(|chat| !chat.denied.iter().any(|denied| denied.turn == turn))
        })
        && params["vwBrowserStopIntentStale"] != true;
    let lifted = if expected.is_none() && stopped_before_send {
        lift_members(&mut chats, family, &id, browser_message, stopped_turn_ended)
    } else {
        Vec::new()
    };
    if !matches!(method, "turn/start" | "turn/retry") {
        return lifted;
    }
    if let Some(turn) = turn {
        let chat = chats.entry(id.clone()).or_default();
        // A person send can itself be the first G2 admission. Its ticket starts at G2 unless a
        // real Stop raced that send; checked continuations keep their original ticket.
        let started_at = if expected.is_none() && chat.stop_generation <= at_send {
            chat.generation
        } else {
            at_send
        };
        chat.turn = Some((turn.to_owned(), started_at, false));
        chat.turn_producer = producer;
    }
    match (expected, turn) {
        (Some(generation), Some(turn)) => {
            chats.entry(id).or_default().started = Some((turn.to_owned(), generation));
        }
        (None, _) => {
            if let Some(chat) = chats.get_mut(&id) {
                chat.started = None;
            }
        }
        (Some(_), None) => {}
    }
    lifted
}

fn lift_members(
    chats: &mut HashMap<String, Chat>,
    family: Vec<String>,
    id: &str,
    browser_message: bool,
    stopped_turn_ended: bool,
) -> Lifted {
    let mut lifted = Vec::new();
    for member in family {
        let chat = chats.entry(member.clone()).or_default();
        if member != id && chat.aimed {
            continue;
        }
        if browser_message
            && chat.unresolved_child_stop.is_none()
            && let Some(stop) = chat.browser_stop_generation.take()
        {
            chat.browser_lift_generation = Some(stop);
            lifted.push((member.clone(), stop));
        }
        if stopped_turn_ended {
            chat.stopped_by_person = false;
            if chat.unresolved_child_stop.is_none() {
                chat.hook_fence = None;
            }
            chat.aimed = false;
            chat.settled = false;
            chat.stopping = 0;
        }
    }
    lifted
}

fn retry_terminal_in_store(shared: &Shared, id: &str, turn: &str) -> bool {
    shared.store.view(id).is_some_and(|view| {
        view.state["turns"].as_array().is_some_and(|turns| {
            turns.iter().any(|entry| {
                entry["id"] == turn
                    && matches!(
                        entry["status"].as_str(),
                        Some("completed" | "failed" | "interrupted" | "cancelled")
                    )
            })
        })
    })
}
