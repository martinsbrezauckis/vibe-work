//! Hook admission and stream-order observations for stopped turns and child sessions.
//! Depends on the parent Stop state; dispatch and authenticated tool hooks call its exported checks.
use super::{
    Chat, HookFence, Shared, epoch, hook_admission, note_stopped, producer_now, prune_denied,
};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Whether the chat's newest turn is one a Stop ended, so a subagent seen now belongs to stopped work: the latest turn
/// its event stream showed, or, while the stream showed none, the newest turn the store knows (none known counts as
/// stopped). A chat with no remembered Stop is never in this state.
fn stream_shows_stopped_turn(shared: &Shared, id: &str, chat: &Chat) -> bool {
    if chat.denied.is_empty() {
        return false;
    }
    let stopped = |turn: &str| chat.denied.iter().any(|denied| denied.turn == turn);
    match &chat.stream_turn {
        Some(turn) => {
            if stopped(turn) {
                return true;
            }
            // A newer denied turn can be in the store before its event reaches the pump. Until
            // the stream itself shows a turn after it, a child may still belong to that Stop.
            let Some(view) = shared.store.view(id) else {
                return false;
            };
            let Some(turns) = view.state["turns"].as_array() else {
                return false;
            };
            let position = |name: &str| turns.iter().position(|row| row["id"] == name);
            let shown = position(turn);
            chat.denied.iter().any(|denied| {
                position(&denied.turn)
                    .is_some_and(|stopped_at| shown.is_none_or(|shown_at| stopped_at > shown_at))
            })
        }
        None => newest_turn(shared, id).is_none_or(|turn| stopped(&turn)),
    }
}

/// The turn the store shows as the chat's current one (running, else the last).
fn newest_turn(shared: &Shared, id: &str) -> Option<String> {
    let view = shared.store.view(id)?;
    view.state["session"]["status"]["activeTurnId"]
        .as_str()
        .or_else(|| view.state["turns"].as_array()?.last()?["id"].as_str())
        .map(str::to_owned)
}

/// Whether a pre-tool hook of `source` (owned by `owner`) must be refused for the turn it belongs to: its proven turn is
/// one a Stop ended, or it proves no turn while a Stop of either chat is remembered. This holds for every tool; the
/// hook fence lifting with the next message does not reopen the stopped turn's hooks.
pub(crate) fn hook_turn_denied(
    shared: &Shared,
    source: &str,
    owner: &str,
    turn: Option<&str>,
) -> bool {
    prune_denied(shared, &[source, owner]);
    // A subagent of an owner whose stream still shows only a stopped turn, that `deny_stopped_child` has not judged yet
    // (published, listed by a snapshot or a callback, or not known at all): it may have been spawned by stopped work and
    // its turns were not denied, so it is refused until its publication has been judged.
    let owner_id = shared.channels.canonical(owner);
    let source_id = shared.channels.canonical(source);
    {
        let chats = shared.stops.chats();
        let owner_stopped = chats
            .get(&owner_id)
            .is_some_and(|chat| stream_shows_stopped_turn(shared, &owner_id, chat));
        let count = stop_count(&chats, &owner_id);
        let judged = chats.get(&source_id).is_some_and(|chat| {
            chat.judged
                .as_ref()
                .is_some_and(|(by, under)| *by == owner_id && *under == count)
        });
        if owner_stopped && source_id != owner_id && !judged {
            return true;
        }
    }
    let chats = shared.stops.chats();
    if chats
        .get(&source_id)
        .is_some_and(|chat| chat.unresolved_child_stop.is_some())
    {
        return true;
    }
    let mut kept = [source, owner]
        .into_iter()
        .filter_map(|id| chats.get(&shared.channels.canonical(id)));
    match turn {
        Some(turn) => kept.any(|chat| chat.denied.iter().any(|denied| denied.turn == turn)),
        None => kept.any(|chat| !chat.denied.is_empty()),
    }
}

/// Whether an authenticated pre-tool hook may still belong to a turn stopped by the person.
/// A later turn event alone cannot prove that the hook came from a new request.
#[cfg(test)]
pub(crate) fn hook_fenced(shared: &Shared, session: &str) -> bool {
    shared
        .stops
        .chats()
        .get(&shared.channels.canonical(session))
        .is_some_and(|chat| chat.hook_fence.is_some())
}

pub(crate) const STOPPED_HOOK: &str = "Not run: this tool call belongs to a stopped turn.";

/// The hook's source and parent generations at admission. A Stop during an open hook invalidates
/// this ticket even if the person starts another turn before the old hook finishes.
pub(crate) fn hook_ticket(
    shared: &Shared,
    source: &str,
    owner: &str,
) -> Result<(u64, u64), String> {
    let source = shared.channels.canonical(source);
    let owner = shared.channels.canonical(owner);
    let mut chats = shared.stops.chats();
    let current = shared.store.generation_guard();
    epoch::sync(
        chats.entry(source.clone()).or_default(),
        current.generation(),
    );
    epoch::sync(
        chats.entry(owner.clone()).or_default(),
        current.generation(),
    );
    let source_chat = chats.get(&source);
    let owner_chat = chats.get(&owner);
    if source_chat.is_some_and(|chat| chat.hook_fence.is_some())
        || owner_chat.is_some_and(|chat| chat.hook_fence.is_some())
    {
        return Err(STOPPED_HOOK.into());
    }
    Ok((
        source_chat.map_or(0, |chat| chat.generation),
        owner_chat.map_or(0, |chat| chat.generation),
    ))
}

/// Recheck after any person wait or other await in a pre-tool hook, before allowing execution.
pub(crate) fn hook_ticket_still(
    shared: &Shared,
    source: &str,
    owner: &str,
    ticket: (u64, u64),
) -> Result<(), String> {
    if hook_ticket(shared, source, owner)? == ticket {
        Ok(())
    } else {
        Err(STOPPED_HOOK.into())
    }
}

/// The generation an app send for `turn` is bound to: the one the chat's latest turn started under when `turn` is
/// that turn, else the chat's current generation.
pub(crate) fn turn_generation(shared: &Shared, session: &str, turn: Option<&str>) -> u64 {
    let id = shared.channels.canonical(session);
    let mut chats = shared.stops.chats();
    let current = shared.store.generation_guard();
    let chat = chats.entry(id).or_default();
    epoch::sync(chat, current.generation());
    match &chat.turn {
        Some((latest, started, _)) if Some(latest.as_str()) == turn => *started,
        _ => chat.generation,
    }
}

/// Failed or interrupted turns invalidate old decisions once; hook disconnect closes their prompts.
#[cfg(test)]
pub(crate) fn observe(shared: &Shared, change: &vw_session::Change) {
    observe_from(shared, change, None, None);
}

/// Follows the event stream's own order for what a child's publication means: the latest turn it showed for a chat, and
/// the children it publishes (`deny_stopped_child`).
fn follow_stream(shared: &Shared, change: &vw_session::Change) {
    match change {
        vw_session::Change::TurnUpserted { session_id, turn } => {
            let Some(turn_id) = turn["id"].as_str() else {
                return;
            };
            let running = turn["status"] == "in_progress";
            // The store applied this event already: its order of the chat's turns says which one is later.
            let order: Vec<String> = shared.store.view(session_id).map_or_else(Vec::new, |view| {
                view.state["turns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|turn| turn["id"].as_str().map(str::to_owned))
                    .collect()
            });
            let position = |id: &str| order.iter().position(|known| known == id);
            let id = shared.channels.canonical(session_id);
            let mut chats = shared.stops.chats();
            let chat = chats.entry(id).or_default();
            let stopped = |turn: &str| chat.denied.iter().any(|denied| denied.turn == turn);
            let fresh = running && !stopped(turn_id);
            let moves = match chat.stream_turn.as_deref() {
                Some(current) if current == turn_id => false,
                Some(current) => match (position(current), position(turn_id)) {
                    (Some(current), Some(candidate)) => candidate > current,
                    // The turn it showed left the store: only a running turn that no Stop ended replaces it.
                    (None, Some(_)) => fresh,
                    // A turn the store does not order cannot be told to be later.
                    (_, None) => false,
                },
                None => fresh,
            };
            if moves {
                chat.stream_turn = Some(turn_id.to_owned());
            }
        }
        vw_session::Change::ChildUpserted { session_id, child } => {
            deny_stopped_child(shared, session_id, child);
        }
        // A snapshot of the parent lists its children at once, and a callback can name a subagent before its row exists.
        vw_session::Change::Replaced { session_id } if shared.stops.any_denied() => {
            let children = shared
                .store
                .view(session_id)
                .map(|view| view.state["childSessions"].clone());
            for child in children
                .as_ref()
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                deny_stopped_child(shared, session_id, child);
            }
        }
        vw_session::Change::CallbacksChanged { session_id, .. } if shared.stops.any_denied() => {
            let parent = shared.channels.canonical(session_id);
            for card in shared.gate.open_callbacks() {
                if card.session_id != parent
                    && shared.channels.callback_parent(&card.id).as_deref() == Some(parent.as_str())
                {
                    deny_stopped_child(
                        shared,
                        session_id,
                        &json!({"id": card.session_id, "status": {"type": "blocked"}}),
                    );
                }
            }
        }
        _ => {}
    }
}

/// A child the stream publishes (or updates) for `parent`. When the latest turn the stream showed for the parent is one a
/// Stop ended, the child was spawned by stopped work even if it was published after the Stop took its family: its running
/// turns are denied (and, when none can be named, its hooks are fenced until its stopped work is resolved) before any of its
/// hooks can pass. A child published after a later turn started in the stream is that turn's, and is left alone.
fn deny_stopped_child(shared: &Shared, parent: &str, child: &Value) {
    let Some(child_id) = child["id"].as_str().filter(|id| !id.is_empty()) else {
        return;
    };
    let parent = shared.channels.canonical(parent);
    let child_chat = shared.channels.canonical(child_id);
    {
        let mut chats = shared.stops.chats();
        if !parent_stopped(shared, &chats, &parent)
            && chats
                .get(&child_chat)
                .is_none_or(|chat| chat.unresolved_child_stop.is_none())
        {
            let count = stop_count(&chats, &parent);
            chats.entry(child_chat).or_default().judged = Some((parent, count));
            return;
        }
    }
    let turns = child_turns(shared, child_id, child);
    let producer = producer_now(shared);
    let mut chats = shared.stops.chats();
    // Judged again under the same lock the denial is recorded under: the owner may have moved on meanwhile.
    let stopped_work = parent_stopped(shared, &chats, &parent);
    let count = stop_count(&chats, &parent);
    let stopped_owner_turn = chats
        .get(&parent)
        .and_then(|owner| (owner.stopped_turns.len() == 1).then(|| owner.stopped_turns[0].clone()));
    let stopped_owner_producer = chats.get(&parent).and_then(|owner| {
        stopped_owner_turn.as_deref().and_then(|turn| {
            owner
                .denied
                .iter()
                .find(|denied| denied.turn == turn)
                .and_then(|denied| denied.producer)
        })
    });
    let chat = chats.entry(child_chat).or_default();
    let unclassified_prior_turn = shared.store.view(child_id).is_some_and(|view| {
        view.state["turns"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"].as_str().is_some_and(|id| {
                    !turns.iter().any(|running| running == id)
                        && !chat.denied.iter().any(|denied| denied.turn == id)
                })
            })
        })
    });
    if stopped_work
        && chat.unresolved_child_stop.is_none()
        && (turns.is_empty() || unclassified_prior_turn)
    {
        chat.hook_fence = Some(HookFence::Unsettled(chat.generation));
        chat.unresolved_child_stop = Some((
            chat.generation,
            parent.clone(),
            stopped_owner_turn.clone(),
            stopped_owner_producer,
        ));
    }
    resolve_unresolved_child_stop(shared, chat, child_id, None);
    // A resolved older child Stop no longer shields the currently running turns from this Stop.
    if stopped_work && chat.unresolved_child_stop.is_none() {
        for turn in &turns {
            if !stopped_owner_turn.as_ref().is_some_and(|owner_turn| {
                child_turn_started_after_owner(shared, &parent, owner_turn, child_id, turn)
            }) {
                note_stopped(chat, Some(turn), producer);
            }
        }
    }
    // Marked only now that its denial or fence (or the verdict that it is later work) is recorded.
    chat.judged = Some((parent, count));
}

/// A child turn beginning no earlier than the owner's next turn belongs to later work, even if
/// that parent's event has not reached the Stop observer yet.
fn child_turn_started_after_owner(
    shared: &Shared,
    owner: &str,
    owner_turn: &str,
    child_id: &str,
    child_turn: &str,
) -> bool {
    let Some(owner_view) = shared.store.view(owner) else {
        return false;
    };
    let Some(owner_rows) = owner_view.state["turns"].as_array() else {
        return false;
    };
    let Some(position) = owner_rows.iter().position(|row| row["id"] == owner_turn) else {
        return false;
    };
    let Some(next_started) = owner_rows
        .get(position + 1)
        .and_then(|row| row["startedAt"].as_i64())
    else {
        return false;
    };
    shared.store.view(child_id).is_some_and(|view| {
        view.state["turns"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"] == child_turn
                    && row["startedAt"]
                        .as_i64()
                        .is_some_and(|started| started >= next_started)
            })
        })
    })
}

/// The only release of an unnamed stopped child's denial. Invariant: the marker and its hook
/// fence clear only after the stopped child's own turn ID enters denied history, or after the
/// child's session is conclusively gone. A later active turn, idle row, snapshot, or parent send
/// is not proof of either condition.
fn resolve_unresolved_child_stop(
    shared: &Shared,
    chat: &mut Chat,
    child_id: &str,
    removed_id: Option<&str>,
) {
    let Some((generation, owner, owner_turn, producer)) = chat.unresolved_child_stop.clone() else {
        return;
    };
    let gone = removed_id.is_some_and(|removed| {
        shared.store.view(removed).is_none() && shared.store.view(child_id).is_none()
    });
    let identified = if gone {
        None
    } else {
        owner_turn
            .as_deref()
            .and_then(|turn| identify_stopped_child_turn(shared, &owner, turn, child_id))
    };
    if let Some(turn) = identified {
        note_stopped(chat, Some(&turn), producer);
        if !chat.denied.iter().any(|denied| denied.turn == turn) {
            return;
        }
    } else if !gone {
        return;
    }
    chat.unresolved_child_stop = None;
    if !chat.stopped_by_person
        && chat
            .hook_fence
            .is_some_and(|fence| fence.generation() == generation)
    {
        chat.hook_fence = None;
    }
}

/// Store order and start times must identify exactly one child turn started during the stopped
/// owner turn and before its next turn. A later row naming C2 cannot identify an unnamed C1.
fn identify_stopped_child_turn(
    shared: &Shared,
    owner: &str,
    owner_turn: &str,
    child_id: &str,
) -> Option<String> {
    let child_view = shared.store.view(child_id)?;
    let child_turns = child_view.state["turns"].as_array()?;
    let owner_view = shared.store.view(owner)?;
    let owner_turns = owner_view.state["turns"].as_array()?;
    let stopped_at = owner_turns.iter().position(|row| row["id"] == owner_turn)?;
    let started = owner_turns[stopped_at]["startedAt"].as_i64()?;
    let stopped = owner_turns[stopped_at]["completedAt"].as_i64()?;
    let before = owner_turns
        .get(stopped_at + 1)
        .and_then(|row| row["startedAt"].as_i64())?;
    let mut matching = child_turns.iter().filter(|row| {
        row["startedAt"]
            .as_i64()
            .is_some_and(|time| time >= started && time <= stopped && time < before)
            && (row["status"] == "in_progress"
                || row["completedAt"]
                    .as_i64()
                    .is_some_and(|time| time >= stopped))
    });
    let identified = matching.next()?["id"].as_str()?.to_owned();
    matching.next().is_none().then_some(identified)
}

/// Whether the latest turn the stream showed for `parent` is one a Stop ended ([`stream_shows_stopped_turn`]).
fn parent_stopped(shared: &Shared, chats: &HashMap<String, Chat>, parent: &str) -> bool {
    chats
        .get(parent)
        .is_some_and(|chat| stream_shows_stopped_turn(shared, parent, chat))
}

/// The Stops of `parent` so far: a judgment of its subagents is only good for the Stop it was made under.
fn stop_count(chats: &HashMap<String, Chat>, parent: &str) -> u64 {
    chats.get(parent).map_or(0, |chat| chat.stop_generation)
}

/// The turns a child's row and store identify as running. An idle row and ended store turns do not
/// prove that a pre-tool hook of an unnamed stopped turn cannot still arrive.
fn child_turns(shared: &Shared, child_id: &str, child: &Value) -> Vec<String> {
    let mut turns: Vec<String> = Vec::new();
    let mut add = |turn: Option<&str>| {
        if let Some(turn) = turn.filter(|turn| !turn.is_empty())
            && !turns.iter().any(|known| known == turn)
        {
            turns.push(turn.to_owned());
        }
    };
    add(child["status"]["activeTurnId"].as_str());
    if let Some(view) = shared.store.view(child_id) {
        add(view.state["session"]["status"]["activeTurnId"].as_str());
        for turn in view.state["turns"].as_array().into_iter().flatten() {
            if turn["status"] == "in_progress" {
                add(turn["id"].as_str());
            }
        }
    }
    turns
}

pub(crate) fn observe_from(
    shared: &Shared,
    change: &vw_session::Change,
    producer: Option<u64>,
    boundary: Option<u64>,
) {
    follow_stream(shared, change);
    match change {
        vw_session::Change::TurnUpserted { session_id, turn } => {
            let status = turn["status"].as_str();
            let turn_id = turn["id"].as_str();
            let id = shared.channels.canonical(session_id);
            let family = if status == Some("in_progress") {
                crate::stop_tree::family(shared, &id)
            } else {
                Vec::new()
            };
            let mut rose = false;
            {
                let mut chats = shared.stops.chats();
                let ended = matches!(
                    status,
                    Some("completed" | "failed" | "interrupted" | "cancelled")
                );
                let current = shared.store.generation_guard();
                let admitted = current.generation();
                let superseded =
                    producer.is_some_and(|source| admitted.is_some_and(|now| source < now));
                let chat = chats.entry(id.clone()).or_default();
                epoch::sync(chat, admitted);
                if superseded && (boundary.is_none() || status == Some("in_progress")) {
                    return;
                }
                let newer_live = boundary.or(producer).is_some_and(|boundary| {
                    chat.turn_producer.is_some_and(|origin| origin >= boundary)
                        && chat.turn.as_ref().is_some_and(|(latest, _, done)| {
                            !*done && Some(latest.as_str()) != turn_id
                        })
                });
                if ended
                    && chat
                        .started
                        .as_ref()
                        .is_some_and(|(started, _)| Some(started.as_str()) == turn_id)
                {
                    chat.started = None;
                }
                let previous = chat.turn.as_ref().map(|(id, _, _)| id.clone());
                track_turn(chat, turn_id, status == Some("in_progress"), ended);
                if status == Some("in_progress")
                    && chat
                        .turn
                        .as_ref()
                        .is_some_and(|(id, _, _)| Some(id.as_str()) == turn_id)
                    && (previous.as_deref() != turn_id || chat.turn_producer.is_none())
                {
                    chat.turn_producer = producer;
                }
                if matches!(status, Some("failed" | "interrupted")) {
                    let counted = turn_id.is_some() && chat.ended.as_deref() == turn_id;
                    if !counted && !newer_live {
                        // The producer advance already invalidated old tickets. Counting a
                        // boundary or superseded terminal event as another Stop would invalidate
                        // tickets captured in the new generation before this effect arrived.
                        if boundary.is_none() && !superseded {
                            chat.generation += 1;
                            rose = true;
                        }
                        chat.ended = turn_id.map(str::to_owned);
                    }
                }
                // Any turn of the chat other than the ones its settled Stop ended starts fresh.
                if status == Some("in_progress")
                    && let Some(turn) = turn_id
                {
                    epoch::lift_family(&mut chats, &id, turn, family);
                }
                drop(current);
            }
            if rose {
                shared.stops.ended.notify_waiters();
            }
            shared.stops.scheduled_hook_changed.notify_waiters();
        }
        vw_session::Change::EntryUpserted {
            session_id,
            entry,
            replaced: false,
        } => {
            hook_admission::observe_schedule(shared, session_id, entry, producer);
        }
        vw_session::Change::SessionPatched { .. } => {
            shared.stops.scheduled_hook_changed.notify_waiters();
        }
        // A chat that never saw a Stop is forgotten (its lookups answer 0 either way); a stopped one keeps its
        // generation, so an old continuation never sees 0 again.
        vw_session::Change::Removed { session_id } => {
            removed_session(shared, session_id);
        }
        _ => {}
    }
}

/// A session-removal event is conclusive only after the store has removed that session too.
fn removed_session(shared: &Shared, session_id: &str) {
    let id = shared.channels.canonical(session_id);
    let gone = shared.store.view(session_id).is_none() && shared.store.view(&id).is_none();
    {
        let mut chats = shared.stops.chats();
        if let Some(chat) = chats.get_mut(&id) {
            resolve_unresolved_child_stop(shared, chat, &id, Some(session_id));
            if gone {
                chat.denied.clear();
            }
        }
        if chats
            .get(&id)
            .is_some_and(|c| c.generation == 0 && c.unresolved_child_stop.is_none())
            && gone
        {
            chats.remove(&id);
        }
    }
    shared.stops.ended.notify_waiters();
    shared.stops.scheduled_hook_changed.notify_waiters();
}

/// The pump's view of the chat's latest turn: a new turn the core did not start itself (a queued message) is taken
/// once the previous one ended; a lagging event of an older turn changes nothing.
fn track_turn(chat: &mut Chat, turn_id: Option<&str>, running: bool, ended: bool) {
    let Some(turn_id) = turn_id else {
        return;
    };
    match &mut chat.turn {
        Some((latest, _, done)) if latest.as_str() == turn_id => *done |= ended,
        Some((_, _, false)) => {}
        _ if running => chat.turn = Some((turn_id.to_owned(), chat.generation, false)),
        _ => {}
    }
}
