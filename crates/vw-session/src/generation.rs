//! Orders producer-tagged channel observations at the store's existing lock.
//!
//! A new generation is admitted before its first state update. Older replies and channel
//! notifications cannot then overwrite that state. Turn origins are learned only from an accepted
//! reply or a turn-start event, never inferred from a session read.

use serde_json::Value;

use crate::session::SessionEntry;
use crate::store::Inner;
use crate::{Applied, Change, LoadError, LoadKind, Notification, SessionStore};

/// An arrival fence captured for one session before a resume request is sent.
#[derive(Clone, Debug)]
pub struct ResumeFence {
    session_id: String,
    generation: Option<u64>,
    watermark: u64,
    serial: u128,
}

impl ResumeFence {
    /// Session to which this fence belongs.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

/// A resume response can have been produced before a current-generation turn event arrived.
/// Preserve only proven live turns missing from that response, never infer origin from the read.
pub(crate) fn preserve_live_turns(entry: &SessionEntry, next: &mut Value, generation: u64) {
    let missing: Vec<Value> = entry.state["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|turn| turn["status"] == "in_progress")
        .filter_map(|turn| turn["id"].as_str().map(|id| (id, turn)))
        .filter(|(id, _)| entry.turn_generations.get(*id) == Some(&generation))
        .filter(|(id, _)| {
            !next["turns"]
                .as_array()
                .is_some_and(|turns| turns.iter().any(|turn| turn["id"] == *id))
        })
        .map(|(_, turn)| turn.clone())
        .collect();
    if missing.is_empty() {
        return;
    }
    let active_is_missing = entry
        .state
        .pointer("/session/status/activeTurnId")
        .and_then(Value::as_str)
        .is_some_and(|id| missing.iter().any(|turn| turn["id"] == id));
    if !next["turns"].is_array() {
        next["turns"] = Value::Array(Vec::new());
    }
    if let Some(turns) = next["turns"].as_array_mut() {
        turns.extend(missing);
    }
    if active_is_missing
        && let Some(session) = next.get_mut("session").and_then(Value::as_object_mut)
    {
        session.insert("status".into(), entry.state["session"]["status"].clone());
    }
}

impl Inner {
    // Publish newly learned provenance even if the snapshot already contained this turn. The
    // subscriber may have received that snapshot before the accepted reply or duplicate event.
    fn publish_origin_if_needed(&mut self, session_id: &str, turn_id: &str, result: &mut Applied) {
        if result.changes.iter().any(
            |change| matches!(change, Change::TurnUpserted { turn, .. } if turn["id"] == turn_id),
        ) {
            return;
        }
        let turn = self
            .sessions
            .get(session_id)
            .and_then(|entry| entry.state["turns"].as_array())
            .and_then(|turns| {
                turns
                    .iter()
                    .find(|turn| turn["id"] == turn_id && turn["status"] == "in_progress")
            })
            .cloned();
        if let Some(turn) = turn {
            result.changes.extend(
                self.emit_all(vec![Change::TurnUpserted {
                    session_id: session_id.to_owned(),
                    turn,
                }])
                .changes,
            );
        }
    }

    fn admit_generation(&mut self, generation: u64) -> Option<Applied> {
        let mut boundary = Applied::default();
        match self.generation {
            Some(current) if generation < current => return None,
            Some(current) if generation == current => return Some(boundary),
            Some(previous_generation) => {
                boundary.boundary_generation = Some(generation);
                // The old channel's unfinished turns are known before any new-generation update.
                let interrupted: Vec<_> = self
                    .sessions
                    .iter()
                    .map(|(id, entry)| {
                        let turns = entry.state["turns"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|turn| turn["status"] == "in_progress")
                            .filter_map(|turn| turn["id"].as_str())
                            .filter(|turn| {
                                entry
                                    .turn_generations
                                    .get(*turn)
                                    .is_some_and(|origin| *origin < generation)
                            })
                            .map(str::to_owned)
                            .collect::<Vec<_>>();
                        (id.clone(), turns)
                    })
                    .collect();
                self.clear_generation_pending();
                for entry in self.sessions.values_mut() {
                    // Event IDs and held replay belong to a producer, not to the session across
                    // replacement. A later snapshot establishes the new stream's baseline.
                    entry.log.clear();
                    entry.resume_log.clear();
                    entry.last_event_id = 0;
                    entry.state["eventId"] = Value::from(0);
                    entry.resync_pending = false;
                    entry.hole_read = None;
                    entry.reread_later = false;
                    entry.resynced_for_entry = None;
                    entry.generation = Some(generation);
                }
                // These changes end work from the previous producer. If a new snapshot overtakes
                // them at a client, their old tag prevents an idle patch from hiding a live turn.
                self.publishing_generation = Some(previous_generation);
                for (id, turns) in interrupted {
                    let mut applied = self.mark_interrupted(&id, &turns);
                    boundary.changes.append(&mut applied.changes);
                    boundary.actions.append(&mut applied.actions);
                }
                self.publishing_generation = None;
            }
            None => {
                for entry in self.sessions.values_mut() {
                    entry.generation = Some(generation);
                }
            }
        }
        self.generation = Some(generation);
        Some(boundary)
    }
}

impl SessionStore {
    /// Establishes a replacement boundary before work on the given producer is admitted.
    /// Returns `None` for a superseded producer, otherwise the boundary effects.
    #[must_use = "boundary actions must be carried out"]
    pub fn advance_generation(&self, generation: u64) -> Option<Applied> {
        self.with(|inner| inner.admit_generation(generation))
    }

    /// The highest admitted generation, if any.
    #[must_use]
    pub fn generation(&self) -> Option<u64> {
        self.with(|inner| inner.generation)
    }

    /// Records a channel event, ignoring one from a superseded producer.
    #[must_use = "actions in the result must be carried out"]
    pub fn apply_from(&self, generation: u64, notification: Notification) -> Applied {
        self.with(|inner| {
            let Some(mut boundary) = inner.admit_generation(generation) else {
                return Applied::default();
            };
            let mut learned = None;
            if notification.method == "turn/started"
                && notification.params["eventId"].as_u64().is_some()
                && notification.params["turn"]["status"] == "in_progress"
                && let (Some(session), Some(turn)) = (
                    notification.params["sessionId"].as_str(),
                    notification
                        .params
                        .pointer("/turn/id")
                        .and_then(Value::as_str),
                )
            {
                if let Some(entry) = inner.sessions.get_mut(session) {
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        entry.turn_generations.entry(turn.to_owned())
                    {
                        slot.insert(generation);
                        learned = Some((session.to_owned(), turn.to_owned()));
                    }
                } else {
                    inner.reserve_pending(session);
                    inner
                        .pending_turn_generations
                        .entry(session.to_owned())
                        .or_default()
                        .entry(turn.to_owned())
                        .or_insert(generation);
                }
            }
            if notification.params["eventId"].as_u64().is_some()
                && let Some(session) = notification.params["sessionId"].as_str()
                && let Some(entry) = inner.sessions.get_mut(session)
            {
                inner.event_serial += 1;
                entry.remember_resume_arrival(inner.event_serial, notification.clone());
            }
            inner.publishing_generation = Some(generation);
            let mut result = inner.apply(notification);
            if let Some((session, turn)) = learned {
                inner.publish_origin_if_needed(&session, &turn, &mut result);
            }
            inner.publishing_generation = None;
            boundary.changes.append(&mut result.changes);
            boundary.actions.append(&mut result.actions);
            boundary.producer_generation = Some(generation);
            boundary
        })
    }

    /// Records a reply's accepted turn, ignoring a reply from a superseded producer.
    pub fn note_accepted_turn_from(
        &self,
        generation: u64,
        session_id: &str,
        turn: &Value,
    ) -> Applied {
        self.with(|inner| {
            let Some(mut boundary) = inner.admit_generation(generation) else {
                return Applied::default();
            };
            let mut learned = None;
            if turn["status"] == "in_progress"
                && let Some(id) = turn["id"].as_str()
                && let Some(entry) = inner.sessions.get_mut(session_id)
                && let std::collections::btree_map::Entry::Vacant(slot) =
                    entry.turn_generations.entry(id.to_owned())
            {
                slot.insert(generation);
                learned = Some(id);
            }
            inner.publishing_generation = Some(generation);
            let mut result = inner.note_accepted_turn(session_id, turn);
            if let Some(id) = learned {
                inner.publish_origin_if_needed(session_id, id, &mut result);
            }
            inner.publishing_generation = None;
            boundary.changes.append(&mut result.changes);
            boundary.actions.append(&mut result.actions);
            boundary.producer_generation = Some(generation);
            boundary
        })
    }

    /// Captures a session's numbering and arrival position before sending resume or reopen.
    #[must_use]
    pub fn resume_fence(&self, session_id: &str) -> Option<ResumeFence> {
        self.with(|inner| {
            let entry = inner.sessions.get(session_id)?;
            Some(ResumeFence {
                session_id: session_id.to_owned(),
                generation: inner.generation,
                watermark: entry.last_event_id,
                serial: inner.event_serial,
            })
        })
    }

    /// Captures all loaded sessions before an implicit `session/continue` selects one.
    #[must_use]
    pub fn resume_fences(&self) -> Vec<ResumeFence> {
        self.with(|inner| {
            inner
                .sessions
                .iter()
                .map(|(id, entry)| ResumeFence {
                    session_id: id.clone(),
                    generation: inner.generation,
                    watermark: entry.last_event_id,
                    serial: inner.event_serial,
                })
                .collect()
        })
    }

    /// Loads a tagged resume reply with its pre-request arrival fence.
    ///
    /// # Errors
    /// [`LoadError`] when the state lacks a session id. `Ok(None)` is a superseded reply.
    pub fn load_resume_from(
        &self,
        generation: u64,
        state: Value,
        fence: Option<&ResumeFence>,
    ) -> Result<Option<Applied>, LoadError> {
        self.load_tagged(generation, state, LoadKind::Resume, fence)
    }

    /// Loads a reply only if its producing generation has not been superseded.
    ///
    /// # Errors
    /// [`LoadError`] when the state lacks a session id. `Ok(None)` is a superseded reply.
    pub fn load_from(
        &self,
        generation: u64,
        state: Value,
        kind: LoadKind,
    ) -> Result<Option<Applied>, LoadError> {
        self.load_tagged(generation, state, kind, None)
    }

    fn load_tagged(
        &self,
        generation: u64,
        state: Value,
        kind: LoadKind,
        fence: Option<&ResumeFence>,
    ) -> Result<Option<Applied>, LoadError> {
        self.with(|inner| {
            if inner.generation.is_some_and(|current| generation < current) {
                return Ok(None);
            }
            // A malformed reply must not admit a boundary whose effects would be lost to an error.
            if state
                .pointer("/session/id")
                .and_then(Value::as_str)
                .is_none()
            {
                return Err(LoadError::MissingSessionId);
            }
            let Some(mut boundary) = inner.admit_generation(generation) else {
                return Ok(None);
            };
            if let Some(fence) = fence
                && kind == LoadKind::Resume
                && fence.generation == Some(generation)
                && state.pointer("/session/id").and_then(Value::as_str)
                    == Some(fence.session_id.as_str())
                && state["eventId"].as_u64().unwrap_or(0) < fence.watermark
                && let Some(entry) = inner.sessions.get_mut(&fence.session_id)
            {
                // Event IDs can restart without a producer replacement. Retain arrivals after
                // the request, even those the old watermark classified as duplicates.
                entry.log = entry
                    .resume_log
                    .iter()
                    .filter(|(serial, _)| *serial > fence.serial)
                    .map(|(_, notification)| notification.clone())
                    .collect();
                entry.hole_read = None;
                entry.reread_later = false;
            }
            inner.publishing_generation = Some(generation);
            let result = inner.load(state, kind);
            inner.publishing_generation = None;
            let mut result = result?;
            boundary.changes.append(&mut result.changes);
            boundary.actions.append(&mut result.actions);
            boundary.producer_generation = Some(generation);
            Ok(Some(boundary))
        })
    }
}

#[cfg(test)]
#[path = "generation_tests.rs"]
mod pending_origin_tests;
