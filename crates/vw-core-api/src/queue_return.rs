//! A message queued behind a stopped or failed turn goes back to the composer; it is never sent.
//!
//! Vibe pauses a session's turn queue when a turn ends `interrupted` or `failed` while messages wait in it
//! (harness `_session.py`: `if status in {"failed","interrupted"}: self._turn_queue.pause()`, the same in 2.26.1,
//! 3.0.0 and 3.0.2), and a paused queue runs again on `session/turn/queue/resume`. After Stop the queued
//! message is not sent: it returns to the composer, and a failed turn is treated the same (a blind retry
//! often fails again). So when Vibe announces a paused queue that holds messages, the core removes each waiting item
//! (`session/turn/queue/remove`: Vibe can then never run it; removing the last item also ends the pause,
//! `_turn_queue.py` `_reset_pause_if_empty`) and hands the removed items to the window (`CoreEvent::QueueReturned`).
//!
//! Depends on: `channels` (the requests), `vw_session::Change`, `event`. Called by: `pump::after_apply` for every change.
//! Invariants: one hand-back runs per session at a time. Successful item ids stay in the owning core until
//! deletion: partial announcements can reach the pump after the worker finishes, and Vibe reports success when
//! removing an already gone item. Keeping the ids across pauses prevents a second event even then. Failed removals
//! remain retryable in Vibe's paused queue (listed, never run, and logged). An edit abandoned by this core
//! also pauses the queue, but is not a Stop: its items stay in Vibe until resumed or an actual turn fails/stops.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use vw_platform::sync::LockRecover;

use serde_json::{Value, json};
use tracing::warn;

use crate::core::Shared;
#[path = "queue_promotion.rs"]
mod promotion;
pub(crate) use promotion::paused_removal;

/// Successful item ids survive worker completion and empty announcements, until the session is deleted.
#[derive(Default)]
pub(crate) struct Returns(Mutex<State>);

#[derive(Default)]
struct State {
    running: HashSet<String>,
    generations: HashMap<String, u64>,
    returned: HashMap<String, HashSet<String>>,
    /// App-acknowledged queue item IDs and their unsettled delivery evidence.
    accepted_prompts: HashMap<String, promotion::AcceptedQueue>,
    /// True only after an ordered, same-channel read confirmed the abandon pause. Queue
    /// notifications have no correlation with an attempt and cannot confirm or retire it.
    abandoned: HashMap<String, HashMap<u64, bool>>,
    next_abandon: u64,
    /// Tickets whose abandon call has not replied yet; nobody else may settle them.
    abandon_pending: HashSet<u64>,
    /// Tickets whose abandon call replied without success (timeout or other ambiguity): the
    /// call may still be applied later, so an unpaused read is not ordered against it and
    /// cannot retire the ticket. A paused read still confirms it.
    abandon_uncertain: HashSet<u64>,
    /// A Resume claim `(generation, replied)`: held while the call may still route, then
    /// until an ordered read of the bound channel (paused or unpaused) or a replacement settles it.
    resuming: HashMap<String, (u64, bool)>,
}

/// Why Resume cannot claim the chat right now.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// A Stop hand-back is taking the messages out.
    Returning,
    /// A Resume call is still in flight.
    Resuming,
    /// An earlier Resume or abandon could not be confirmed and one ordered read did not settle it.
    Unsettled,
}

impl Returns {
    #[expect(
        clippy::expect_used,
        reason = "A queue claim generation must never wrap"
    )]
    fn bump(state: &mut State, session: &str) -> u64 {
        let generation = state.generations.entry(session.to_owned()).or_default();
        *generation = generation
            .checked_add(1)
            .expect("queue claim generation exhausted");
        *generation
    }

    fn generation(&self, session: &str) -> u64 {
        *self
            .0
            .lock_or_recover()
            .generations
            .get(session)
            .unwrap_or(&0)
    }

    pub(crate) fn channel_replaced(&self, session: &str) {
        let mut state = self.0.lock_or_recover();
        Self::bump(&mut state, session);
        state.accepted_prompts.remove(session);
        // An unfinished call may still route to this replacement. Keep the exclusion
        // until its reply/timeout, then replacement can settle delivery.
        if state
            .resuming
            .get(session)
            .is_some_and(|(_, replied)| *replied)
        {
            state.resuming.remove(session);
        }
        state.returned.remove(session);
        // An unconfirmed ticket belongs to the replaced channel; its pause cannot be read from
        // the new one. Confirmed tickets keep protecting the items until a terminal turn or
        // an unpaused read.
        Self::drop_tickets(&mut state, session, false);
    }

    fn drop_tickets(state: &mut State, session: &str, confirmed: bool) {
        let Some(marks) = state.abandoned.get_mut(session) else {
            return;
        };
        let dropped: Vec<u64> = marks
            .iter()
            .filter(|(_, mark)| **mark == confirmed)
            .map(|(ticket, _)| *ticket)
            .collect();
        for ticket in dropped {
            marks.remove(&ticket);
            state.abandon_pending.remove(&ticket);
            state.abandon_uncertain.remove(&ticket);
        }
        if marks.is_empty() {
            state.abandoned.remove(session);
        }
    }

    /// The abandon call has returned: its ticket may now be settled by an ordered read. Only a
    /// successful reply orders a later unpaused read after the abandon.
    pub(crate) fn abandon_replied(&self, ticket: u64, ok: bool) {
        let mut state = self.0.lock_or_recover();
        if state.abandon_pending.remove(&ticket) && !ok {
            state.abandon_uncertain.insert(ticket);
        }
    }

    /// What one ordered read may settle: a replied Resume claim and replied, unconfirmed tickets.
    fn settleable(&self, session: &str, resume: bool) -> (Option<u64>, Vec<(u64, bool)>) {
        let state = self.0.lock_or_recover();
        let claim = resume
            .then(|| state.resuming.get(session))
            .flatten()
            .and_then(|(generation, replied)| replied.then_some(*generation));
        let tickets = state
            .abandoned
            .get(session)
            .map(|marks| {
                marks
                    .iter()
                    .filter(|(ticket, confirmed)| {
                        !**confirmed && !state.abandon_pending.contains(ticket)
                    })
                    .map(|(ticket, _)| (*ticket, state.abandon_uncertain.contains(ticket)))
                    .collect()
            })
            .unwrap_or_default();
        (claim, tickets)
    }

    #[cfg(test)]
    fn begin(&self, session: &str, items: Vec<Value>) -> Vec<Value> {
        self.begin_generation(session, self.generation(session), items)
            .1
    }

    fn begin_generation(
        &self,
        session: &str,
        expected: u64,
        items: Vec<Value>,
    ) -> (u64, Vec<Value>) {
        let mut state = self.0.lock_or_recover();
        if *state.generations.get(session).unwrap_or(&0) != expected
            || state.running.contains(session)
            || state.abandoned.contains_key(session)
            || state.resuming.contains_key(session)
        {
            return (expected, Vec::new());
        }
        let generation = Self::bump(&mut state, session);
        let mut seen = state.returned.get(session).cloned().unwrap_or_default();
        let fresh: Vec<_> = items
            .into_iter()
            .filter(|item| {
                item["id"]
                    .as_str()
                    .is_some_and(|id| seen.insert(id.to_owned()))
            })
            .collect();
        if fresh.is_empty() {
            return (generation, fresh);
        }
        state.running.insert(session.to_owned());
        (generation, fresh)
    }

    #[cfg(test)]
    fn finish(&self, session: &str, returned: &[Value]) {
        self.finish_generation(session, self.generation(session), returned);
    }

    fn finish_generation(&self, session: &str, generation: u64, returned: &[Value]) {
        let mut state = self.0.lock_or_recover();
        if state.generations.get(session) == Some(&generation) {
            state
                .returned
                .entry(session.to_owned())
                .or_default()
                .extend(
                    returned
                        .iter()
                        .filter_map(|item| item["id"].as_str().map(str::to_owned)),
                );
        }
        state.running.remove(session);
    }

    /// Each attempt has its own ticket; mark before the RPC so an early pause is protected.
    pub(crate) fn preserve_abandoned(&self, session: &str) -> Option<u64> {
        let mut state = self.0.lock_or_recover();
        if state.running.contains(session) || state.resuming.contains_key(session) {
            return None;
        }
        Self::bump(&mut state, session);
        state.next_abandon += 1;
        let ticket = state.next_abandon;
        state
            .abandoned
            .entry(session.to_owned())
            .or_default()
            .insert(ticket, false);
        state.abandon_pending.insert(ticket);
        Some(ticket)
    }

    /// An ordered unpaused read or a definite refusal resolves only this attempt. A delayed
    /// older pause can still be in the pump, so the next hand-back must re-read the queue.
    pub(crate) fn abandon_not_paused(&self, session: &str, ticket: u64) {
        let mut state = self.0.lock_or_recover();
        if let Some(marks) = state.abandoned.get_mut(session) {
            if marks.get(&ticket) == Some(&false) {
                marks.remove(&ticket);
                state.abandon_uncertain.remove(&ticket);
            }
            if state.abandoned.get(session).is_some_and(HashMap::is_empty) {
                state.abandoned.remove(session);
            }
        }
    }

    pub(crate) fn abandon_paused(&self, session: &str, ticket: u64) {
        let mut state = self.0.lock_or_recover();
        if let Some(mark) = state
            .abandoned
            .get_mut(session)
            .and_then(|marks| marks.get_mut(&ticket))
        {
            *mark = true;
            state.abandon_uncertain.remove(&ticket);
        }
    }

    /// Resume and a Stop hand-back claim one chat atomically, before either sends to Vibe.
    pub(crate) fn begin_resume(&self, session: &str) -> Result<u64, Refusal> {
        let mut state = self.0.lock_or_recover();
        if state.running.contains(session) {
            return Err(Refusal::Returning);
        }
        match state.resuming.get(session) {
            Some((_, false)) => return Err(Refusal::Resuming),
            Some((_, true)) => return Err(Refusal::Unsettled),
            None => {}
        }
        if state
            .abandoned
            .get(session)
            .is_some_and(|marks| marks.values().any(|confirmed| !*confirmed))
        {
            return Err(Refusal::Unsettled);
        }
        let generation = Self::bump(&mut state, session);
        state
            .resuming
            .insert(session.to_owned(), (generation, false));
        Ok(generation)
    }

    pub(crate) fn resume_replied(
        &self,
        session: &str,
        generation: u64,
        success: bool,
        definite: bool,
    ) {
        let mut state = self.0.lock_or_recover();
        if state
            .resuming
            .get(session)
            .is_none_or(|(current, _)| *current != generation)
        {
            return;
        }
        if !success && definite {
            state.resuming.remove(session);
        } else if let Some((_, replied)) = state.resuming.get_mut(session) {
            *replied = true;
        }
    }

    /// If replacement raced the RPC, settle only after that RPC has finished routing.
    pub(crate) fn resume_replaced(&self, session: &str, generation: u64) -> bool {
        let mut state = self.0.lock_or_recover();
        if state.generations.get(session) != Some(&generation)
            && state.resuming.get(session) == Some(&(generation, true))
        {
            state.resuming.remove(session);
            return true;
        }
        false
    }

    /// Only reads started after the Resume call has finished can settle its delivery.
    pub(crate) fn recovery_generation(&self, session: &str) -> Option<u64> {
        self.0
            .lock_or_recover()
            .resuming
            .get(session)
            .and_then(|(generation, replied)| replied.then_some(*generation))
    }

    pub(crate) fn resume_read(&self, session: &str, generation: u64, paused: bool) {
        let mut state = self.0.lock_or_recover();
        if state
            .resuming
            .get(session)
            .is_none_or(|(current, _)| *current != generation)
        {
            return;
        }
        state.resuming.remove(session);
        if !paused && let Some(marks) = state.abandoned.get_mut(session) {
            marks.retain(|_, confirmed| !*confirmed);
            if marks.is_empty() {
                state.abandoned.remove(session);
            }
        }
    }

    /// Ignore the abandon-pause and its repeats until the queue is actually unpaused again.
    fn observe_queue(&self, session: &str, paused: bool) -> bool {
        let state = self.0.lock_or_recover();
        if state.resuming.contains_key(session) && paused {
            return true;
        }
        // No queue notification carries an abandon ticket, even if it looks like a
        // pause/unpause pair. Protect all unresolved attempts until an ordered read.
        paused && state.abandoned.contains_key(session)
    }

    fn terminal_turn(&self, session: &str) -> bool {
        let mut state = self.0.lock_or_recover();
        // Older terminal events may still be in the pump when abandon is sent. Do not let one
        // erase the mark before the abandon-pause itself has arrived.
        if !state
            .abandoned
            .get(session)
            .is_some_and(|marks| !marks.is_empty() && marks.values().all(|seen| *seen))
        {
            return false;
        }
        state.abandoned.remove(session);
        true
    }

    pub(crate) fn forget(&self, session: &str) {
        let mut state = self.0.lock_or_recover();
        Self::bump(&mut state, session);
        state.returned.remove(session);
        state.accepted_prompts.remove(session);
        Self::drop_tickets(&mut state, session, false);
        Self::drop_tickets(&mut state, session, true);
        state.resuming.remove(session);
    }
}

/// Clears claims that would otherwise stay pending if the sending future is dropped before
/// the reply: an abandon ticket becomes settleable but uncertain, a Resume becomes an ambiguous
/// (replied, unsuccessful) claim that an ordered read settles. Disarmed once the reply is recorded.
pub(crate) struct PendingGuard {
    shared: Arc<Shared>,
    abandon: Option<u64>,
    resume: Option<(String, u64)>,
}

impl PendingGuard {
    pub(crate) fn new(
        shared: &Arc<Shared>,
        abandon: Option<u64>,
        resume: Option<(String, u64)>,
    ) -> Self {
        Self {
            shared: shared.clone(),
            abandon,
            resume,
        }
    }

    pub(crate) fn abandon_done(&mut self) {
        self.abandon = None;
    }

    pub(crate) fn resume_done(&mut self) {
        self.resume = None;
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Some(ticket) = self.abandon.take() {
            self.shared.queue_returns.abandon_replied(ticket, false);
        }
        if let Some((session, generation)) = self.resume.take() {
            self.shared
                .queue_returns
                .resume_replied(&session, generation, false, false);
        }
    }
}

/// One bound, ordered read settles what an earlier lost reply left unconfirmed: a replied
/// Resume claim (when `resume`) and replied abandon tickets. It never sends and drops no items.
pub(crate) async fn settle(shared: &Arc<Shared>, session: &str, resume: bool) {
    let (claim, tickets) = shared.queue_returns.settleable(session, resume);
    if claim.is_none() && tickets.is_empty() {
        return;
    }
    let Some((conn, key)) = shared.channels.bound_with_key(session) else {
        return;
    };
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        conn.request("session/turn/queue/read", json!({"sessionId": session})),
    )
    .await;
    if shared.channels.key_of(session) != Some(key) {
        return;
    }
    let Ok(Ok(reply)) = read else {
        return;
    };
    let Some(paused) = reply["queue"]["paused"].as_bool() else {
        return;
    };
    if let Some(generation) = claim {
        shared
            .queue_returns
            .resume_read(session, generation, paused);
    }
    for (ticket, uncertain) in tickets {
        if paused {
            shared.queue_returns.abandon_paused(session, ticket);
        } else if !uncertain {
            shared.queue_returns.abandon_not_paused(session, ticket);
        }
    }
}

/// Takes the messages of a paused queue out of Vibe and hands them back (see the module docs).
pub(crate) fn observe(shared: &Arc<Shared>, change: &vw_session::Change) {
    if let vw_session::Change::TurnUpserted { session_id, turn } = change {
        if matches!(
            turn["status"].as_str(),
            Some("completed" | "failed" | "interrupted")
        ) {
            reconcile_prompt_receipts(shared, session_id);
        }
        if matches!(turn["status"].as_str(), Some("failed" | "interrupted"))
            && shared.queue_returns.terminal_turn(session_id)
            && let Some(view) = shared.store.view(session_id)
        {
            // Vibe only publishes another pause if it changed. If abandon already paused the
            // queue, a subsequent real Stop still needs to hand the waiting items back.
            observe_queue(shared, session_id, &view.state["turnQueue"]);
        }
        return;
    }
    if let vw_session::Change::QueueReplaced { session_id, queue } = change {
        reconcile_prompt_receipts(shared, session_id);
        observe_queue(shared, session_id, queue);
    }
}

fn reconcile_prompt_receipts(shared: &Shared, id: &str) {
    if let Some(key) = shared.channels.key_of(id)
        && shared.queue_returns.had_queued_prompts(id, key)
        && let Some(view) = shared.store.view(id)
        && shared.channels.key_of(id) == Some(key)
    {
        shared.queue_returns.promotion_pending(id, key, &view.state);
    }
}

/// Revisit a pause that could have arrived while an ultimately refused request was in flight.
pub(crate) fn retry_observed(shared: &Arc<Shared>, session_id: &str) {
    if let Some(view) = shared.store.view(session_id) {
        observe_queue(shared, session_id, &view.state["turnQueue"]);
    }
}

fn observe_queue(shared: &Arc<Shared>, session_id: &str, queue: &Value) {
    let paused = queue["paused"] == true;
    if shared.queue_returns.observe_queue(session_id, paused) || !paused {
        return;
    }
    let items: Vec<Value> = queue["items"].as_array().cloned().unwrap_or_default();
    if !items.is_empty() {
        tokio::spawn(return_items(shared.clone(), session_id.to_owned(), items));
    }
}

pub(crate) fn return_items(
    shared: Arc<Shared>,
    session_id: String,
    items: Vec<Value>,
) -> impl std::future::Future<Output = ()> + Send {
    // Capture synchronously when the worker is created, not when it first gets polled.
    let generation = shared.queue_returns.generation(&session_id);
    let channel = shared.channels.bound_with_key(&session_id);
    async move {
        let _admission = shared.supervisor.admission().await;
        let Some((conn, key)) = channel else {
            return;
        };
        if shared.channels.key_of(&session_id) != Some(key) {
            return;
        }
        settle(&shared, &session_id, false).await;
        let (claim, items) = shared
            .queue_returns
            .begin_generation(&session_id, generation, items);
        if items.is_empty() {
            return;
        }
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            conn.request("session/turn/queue/read", json!({"sessionId": session_id})),
        )
        .await;
        let current = match read {
            Ok(Ok(reply))
                if shared.channels.key_of(&session_id) == Some(key)
                    && shared.queue_returns.generation(&session_id) == claim
                    && reply["queue"].is_object()
                    && reply["queue"]["paused"] == true
                    // Vibe omits an inactive editor; only missing/null may hand items back.
                    && reply["queue"]["editing"].is_null() =>
            {
                reply["queue"]["items"].as_array().cloned()
            }
            _ => None,
        };
        let Some(current) = current else {
            shared
                .queue_returns
                .finish_generation(&session_id, claim, &[]);
            return;
        };
        let ids: HashSet<_> = items
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        let items = current
            .into_iter()
            .filter(|item| item["id"].as_str().is_some_and(|id| ids.contains(id)));
        let mut returned = Vec::new();
        for item in items {
            if shared.channels.key_of(&session_id) != Some(key)
                || shared.queue_returns.generation(&session_id) != claim
            {
                break;
            }
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            match conn
                .request(
                    "session/turn/queue/remove",
                    json!({"sessionId": session_id, "queueItemId": id}),
                )
                .await
            {
                Ok(_) => returned.push(item),
                // A refused removal remains retryable; never claim that its item was returned.
                Err(error) => {
                    warn!(session_id, %error, "queue: a queued message could not be taken back");
                }
            }
        }
        shared
            .queue_returns
            .finish_generation(&session_id, claim, &returned);
        if !returned.is_empty() {
            for item in &returned {
                if let Some(item) = item["id"].as_str() {
                    shared.queue_returns.settle_prompt(&session_id, key, item);
                }
            }
            shared.emit(crate::event::CoreEvent::QueueReturned {
                session_id,
                items: returned,
            });
        }
    }
}

#[cfg(test)]
pub(crate) fn running(shared: &Shared, session: &str) -> bool {
    shared
        .queue_returns
        .0
        .lock_or_recover()
        .running
        .contains(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delayed_partial_announcement_after_the_worker_finishes_is_not_returned_again() {
        let state = Returns::default();
        let items = vec![json!({"id":"first"}), json!({"id":"second"})];
        let claimed = state.begin("chat", items.clone());
        assert_eq!(claimed, items);
        assert_eq!(
            state.begin("chat", vec![items[1].clone()]),
            Vec::<Value>::new()
        );
        state.finish("chat", &claimed);
        // The RPC replies finished before the pump delivered Vibe's partial queue announcement.
        assert_eq!(
            state.begin("chat", vec![items[1].clone()]),
            Vec::<Value>::new()
        );
        let next = vec![items[1].clone(), json!({"id":"next-pause"})];
        assert_eq!(state.begin("chat", next), vec![json!({"id":"next-pause"})]);
        assert_eq!(state.begin("other-chat", items.clone()), items);
    }

    #[test]
    fn abandon_pause_survives_older_updates_until_a_real_unpause() {
        let state = Returns::default();
        let items = vec![json!({"id":"waiting"})];
        let ticket = state.preserve_abandoned("chat").unwrap();
        assert!(!state.observe_queue("chat", false)); // an older notification
        assert_eq!(state.begin("chat", items.clone()), Vec::<Value>::new());
        assert!(state.observe_queue("chat", true));
        assert!(!state.observe_queue("chat", false)); // not correlated with the ticket
        assert_eq!(state.begin("chat", items.clone()), Vec::<Value>::new());
        state.abandon_not_paused("chat", ticket); // ordered read
        assert_eq!(state.begin("chat", items), vec![json!({"id":"waiting"})]);
    }

    #[test]
    fn a_delayed_terminal_before_the_abandon_pause_does_not_release_it() {
        let state = Returns::default();
        state.preserve_abandoned("chat").unwrap();
        // An older turn completion can be in the pump before the abandon notification.
        assert!(!state.terminal_turn("chat"));
        assert!(state.observe_queue("chat", true));
        assert_eq!(
            state.begin("chat", vec![json!({"id":"waiting"})]),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn a_real_terminal_turn_can_end_abandon_preservation() {
        let state = Returns::default();
        let ticket = state.preserve_abandoned("chat").unwrap();
        state.abandon_paused("chat", ticket); // ordered post-reply read
        assert!(state.observe_queue("chat", true));
        assert!(state.terminal_turn("chat"));
        let item = json!({"id":"waiting"});
        assert_eq!(state.begin("chat", vec![item.clone()]), vec![item]);
        assert!(!state.terminal_turn("chat"));
    }

    #[test]
    fn claims_invalidate_deferred_workers_and_replacement_settles_uncertain_resume() {
        let state = Returns::default();
        state.channel_replaced("chat");
        let before_abandon = state.generation("chat");
        let ticket = state.preserve_abandoned("chat").unwrap();
        state.abandon_paused("chat", ticket);
        assert_eq!(
            state
                .begin_generation("chat", before_abandon, vec![json!({"id":"q1"})])
                .1,
            Vec::<Value>::new()
        );
        let resume = state.begin_resume("chat").unwrap();
        state.resume_replied("chat", resume, false, false);
        assert_eq!(
            state.begin_resume("chat"),
            Err(Refusal::Unsettled),
            "ambiguous delivery retains the claim"
        );
        state.channel_replaced("chat");
        let next = state.begin_resume("chat").unwrap();
        state.resume_read("chat", resume, false);
        assert_eq!(
            state.begin_resume("chat"),
            Err(Refusal::Resuming),
            "an old read cannot clear the new claim"
        );
        state.resume_read("chat", next, false);
        assert!(state.begin_resume("chat").is_ok());
    }

    #[test]
    fn replacement_does_not_release_a_resume_still_routing() {
        let state = Returns::default();
        let resume = state.begin_resume("chat").unwrap();
        state.channel_replaced("chat");
        let replacement = state.generation("chat");
        assert_eq!(
            state
                .begin_generation("chat", replacement, vec![json!({"id":"q1"})])
                .1,
            Vec::<Value>::new(),
            "replacement cannot start hand-back while Resume may still route to it"
        );
        state.resume_replied("chat", resume, true, false);
        assert!(state.resume_replaced("chat", resume));
        assert_eq!(state.begin("chat", vec![json!({"id":"q1"})]).len(), 1);
    }

    #[test]
    fn a_paused_recovery_read_settles_resume_without_clearing_abandon() {
        let state = Returns::default();
        let ticket = state.preserve_abandoned("chat").unwrap();
        state.abandon_paused("chat", ticket);
        let generation = state.begin_resume("chat").unwrap();
        assert_eq!(state.recovery_generation("chat"), None);
        state.resume_replied("chat", generation, false, false);
        assert_eq!(state.recovery_generation("chat"), Some(generation));
        state.resume_read("chat", generation, true);
        assert!(state.observe_queue("chat", true));
        assert!(state.begin_resume("chat").is_ok());
    }

    #[test]
    fn old_worker_completion_does_not_poison_a_replacement_channel() {
        let state = Returns::default();
        let (claim, items) = state.begin_generation("chat", 0, vec![json!({"id":"q1"})]);
        state.channel_replaced("chat");
        state.finish_generation("chat", claim, &items);
        assert_eq!(state.begin("chat", vec![json!({"id":"q1"})]), items);
    }

    #[test]
    fn a_failed_removal_can_be_retried() {
        let state = Returns::default();
        let items = vec![json!({"id":"retry"})];
        assert_eq!(state.begin("chat", items.clone()), items);
        state.finish("chat", &[]);
        assert_eq!(state.begin("chat", items.clone()), items);
    }
}
