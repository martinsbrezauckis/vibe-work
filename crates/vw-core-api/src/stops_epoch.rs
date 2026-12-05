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
    let Some(session) = params["sessionId"]
        .as_str()
        .filter(|_| matches!(method, "turn/start" | "turn/retry" | "session/turn/enqueue"))
    else {
        return;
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
        return;
    }
    let chat = chats.entry(id.clone()).or_default();
    sync(chat, current);
    if producer.is_some_and(|producer| {
        chat.admitted_generation
            .is_some_and(|floor| producer < floor)
            || chat.turn_producer.is_some_and(|record| producer < record)
    }) {
        return;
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
        return;
    }
    let stopped_turn_ended = !running
        || chats
            .get(&id)
            .and_then(|chat| chat.turn.as_ref())
            .is_some_and(|(_, _, done)| *done);
    let stopped_before_send = chats
        .get(&id)
        .is_none_or(|chat| chat.stop_generation <= at_send);
    if expected.is_none() && stopped_turn_ended && stopped_before_send {
        for member in family {
            let chat = chats.entry(member.clone()).or_default();
            if member != id && chat.aimed {
                continue;
            }
            chat.stopped_by_person = false;
            chat.hook_fence = None;
            chat.aimed = false;
            chat.settled = false;
            chat.stopping = 0;
        }
    }
    if !matches!(method, "turn/start" | "turn/retry") {
        return;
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
