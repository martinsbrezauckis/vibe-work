//! Session lifecycle on the store: loading results, handoff, removal and list reconciliation.
//!
//! Responsibility: everything that replaces or creates a session's state from a request result
//! (`session/start|resume|read|fork|rewind|compact`) and the local-only session rules. After a load it replays the
//! events that arrived around the response, so notifications overtaking a result are not lost.
//! Depends on: `store`, `session`, `reducer`. Called by: the transport pump after each request.

use serde_json::Value;

use crate::anomaly::AnomalyKind;
use crate::change::{Action, Applied, Change, Notification};
use crate::session::{SessionEntry, merge_suffix, merged_with_prefix, retain_history_prefix};
use crate::store::{Inner, SessionStore};

/// What produced the state being loaded; decides how it is merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadKind {
    /// `session/start` or `session/fork`: a session we just created. It is local-only until the
    /// server's `session/list` shows it.
    New,
    /// `session/resume` or `session/continue`: after a restart. A turn that was running before and
    /// is missing from the resumed state is marked interrupted locally. A verified loaded history
    /// prefix is kept, while the resumed state still resets event bookkeeping as usual.
    Resume,
    /// `session/read`: the latest page. An already-loaded history/turn prefix is kept in front of
    /// it, and entries in the page replace ours (so they win, e.g. `truncated` on effect output).
    Read,
    /// `session/rewind`, `session/compact`, `session/history/clear`: the state is replaced as is.
    Replace,
}

/// Why a state could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    /// `state.session.id` is missing, so the session cannot be keyed.
    #[error("state has no session.id")]
    MissingSessionId,
}

/// One row of the merged session list.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    /// The `PublicSession` object: our live copy when the session is loaded, else the server row.
    pub session: Value,
    /// True when the server's listing does not contain it yet.
    pub local_only: bool,
}

/// Archive metadata reconciled independently of Vibe's live transcript event sequence.
#[derive(Clone, Copy)]
pub(crate) struct ArchiveObservation {
    value: ArchiveValue,
    revision: u128,
}

#[derive(Clone, Copy)]
enum ArchiveValue {
    Unarchived,
    Archived(i64),
}

impl ArchiveValue {
    fn read(session: &Value) -> Option<Self> {
        match session.get("archivedAt")? {
            Value::Null => Some(Self::Unarchived),
            value => value.as_i64().map(Self::Archived),
        }
    }

    fn json(self) -> Value {
        match self {
            Self::Unarchived => Value::Null,
            Self::Archived(at) => Value::from(at),
        }
    }
}

impl SessionStore {
    /// Adopts the `state` from a request result. The session id comes from the state itself.
    ///
    /// # Errors
    /// [`LoadError::MissingSessionId`] when the state has no `session.id`.
    pub fn load(&self, state: Value, kind: LoadKind) -> Result<Applied, LoadError> {
        self.with(|inner| inner.load(state, kind))
    }

    /// Projects a native read into the same session view used by the event stream. A read
    /// older than an event already applied keeps the live state and its event watermark.
    #[must_use]
    pub fn project_read(&self, mut state: Value) -> Value {
        crate::reducer::strip_history_browser_receipts(&mut state);
        self.with(|inner| {
            let Some(entry) = session_id_of(&state).and_then(|id| inner.sessions.get(id)) else {
                return state;
            };
            let mut projected = SessionEntry::new(merged_read(entry, state), false);
            projected.runtime.clone_from(&entry.runtime);
            let _ = projected.fold_runtime_into_session();
            projected.state
        })
    }

    /// Retains a verified loaded history prefix in a same-session resume result, as [`Self::load`]
    /// does. The caller must treat a resume that returned a different session id as a new load.
    #[must_use]
    pub fn project_resume(&self, mut state: Value) -> Value {
        crate::reducer::strip_history_browser_receipts(&mut state);
        self.with(|inner| {
            if let Some(entry) = session_id_of(&state).and_then(|id| inner.sessions.get(id)) {
                retain_history_prefix(&entry.state, &mut state);
            }
            state
        })
    }

    /// Marks the listed turns of `session_id` `interrupted`, whatever status they have now, and
    /// publishes them as `TurnUpserted`. If the active turn was marked, publishes its session status as idle.
    /// For turns the client knows were cut off, whatever status the server reports for them (the caller
    /// decides which). Unknown sessions or turn ids are skipped.
    pub fn mark_interrupted(&self, session_id: &str, turn_ids: &[String]) -> Applied {
        self.with(|inner| inner.mark_interrupted(session_id, turn_ids))
    }

    /// Vibe answered `turn/start` for `session_id` with `turn`. Vibe runs an accepted turn at once but publishes
    /// its events for it only later (seconds, on a busy computer tens of seconds), and until then the chat would read
    /// idle: a second send would then start a turn Vibe refuses as a conflict instead of steering or queuing.
    ///
    /// A running (`in_progress`) turn whose id the session does not list yet is appended and published as
    /// `TurnUpserted`; while the session reads idle, its status gets the same patch Vibe's own turn start sends
    /// (`activeTurnId`, `type: running`), published as `SessionPatched`. A turn Vibe already reported (its events
    /// can overtake the reply) is never touched. Vibe's later events replace both as usual (its start patch is an
    /// `add` and a `replace`, which apply over this one), and so does any snapshot or read.
    pub fn note_accepted_turn(&self, session_id: &str, turn: &Value) -> Applied {
        self.with(|inner| inner.note_accepted_turn(session_id, turn))
    }

    /// Records a successful archive decision for this exact chat without creating a wire event.
    pub fn confirm_archive(&self, id: &str, at: Option<i64>, generation: Option<u64>) {
        self.with(|inner| {
            if generation.is_some() && inner.generation != generation {
                return;
            }
            let revision = inner.next_archive_revision();
            let value = at.map_or(ArchiveValue::Unarchived, ArchiveValue::Archived);
            inner.set_archive(id, ArchiveObservation { value, revision });
        });
    }

    /// Applies current archive metadata to a client reply after the producer and store admitted it.
    pub fn project_archive(&self, state: &mut Value) {
        self.with(|inner| {
            if let Some(known) = session_id_of(state).and_then(|id| inner.archives.get(id)) {
                state["session"]["archivedAt"] = known.value.json();
            }
        });
    }

    /// Orders a listing before a later listing or archive acknowledgement.
    #[must_use]
    pub fn begin_archive_listing(&self) -> u128 {
        self.with(Inner::next_archive_revision)
    }

    /// Drops a session (deleted or closed), e.g. after `session/delete`.
    pub fn remove(&self, session_id: &str) -> Applied {
        self.with(|inner| {
            inner.archives.remove(session_id);
            let _ = inner.take_pending(session_id);
            let _ = inner.take_pending_runtime(session_id);
            inner.pending_turn_generations.remove(session_id);
            if inner.sessions.remove(session_id).is_some() {
                inner.emit_all(vec![Change::Removed {
                    session_id: session_id.to_owned(),
                }])
            } else {
                Applied::default()
            }
        })
    }

    /// Merges a `session/list` page (`items`) with sessions the server does not list yet.
    ///
    /// Sessions that now appear lose their local-only flag. Local-only sessions come first
    /// (newest first), then the server rows in the order given.
    #[must_use]
    pub fn reconcile_listing(
        &self,
        items: &[Value],
        archive_revision: u128,
        generation: Option<u64>,
    ) -> Vec<SessionRow> {
        self.with(|inner| {
            let mut rows = Vec::with_capacity(items.len());
            let mut listed = std::collections::BTreeSet::new();
            for item in items {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                listed.insert(id.to_owned());
                let archive = inner.archive_for_listing(id, item, archive_revision, generation);
                let mut session = match inner.sessions.get_mut(id) {
                    Some(entry) => {
                        entry.local_only = false;
                        entry
                            .state
                            .get("session")
                            .cloned()
                            .unwrap_or_else(|| item.clone())
                    }
                    None => item.clone(),
                };
                if let Some(value) = archive {
                    session["archivedAt"] = value.json();
                }
                rows.push(SessionRow {
                    session,
                    local_only: false,
                });
            }
            let mut local: Vec<SessionRow> = inner
                .sessions
                .iter()
                .filter(|(id, e)| e.local_only && !listed.contains(*id))
                .filter_map(|(_, e)| e.state.get("session").cloned())
                .map(|session| SessionRow {
                    session,
                    local_only: true,
                })
                .collect();
            local.sort_by_key(|r| {
                std::cmp::Reverse(
                    r.session
                        .get("createdAt")
                        .and_then(Value::as_i64)
                        .unwrap_or_default(),
                )
            });
            local.extend(rows);
            local
        })
    }
}

fn session_id_of(state: &Value) -> Option<&str> {
    state.pointer("/session/id").and_then(Value::as_str)
}

impl Inner {
    fn next_archive_revision(&mut self) -> u128 {
        self.archive_revision += 1;
        self.archive_revision
    }

    fn set_archive(&mut self, id: &str, observed: ArchiveObservation) {
        self.archives.insert(id.to_owned(), observed);
        if let Some(entry) = self.sessions.get_mut(id) {
            let value = observed.value.json();
            let session = &mut entry.state["session"];
            if session.get("archivedAt") != Some(&value) {
                session["archivedAt"] = value.clone();
                let _ = self.emit_all(vec![Change::SessionPatched {
                    session_id: id.to_owned(),
                    patch: vec![archive_patch(&value)],
                }]);
            }
        }
    }

    fn archive_for_listing(
        &mut self,
        id: &str,
        item: &Value,
        revision: u128,
        generation: Option<u64>,
    ) -> Option<ArchiveValue> {
        let observed = *self.archives.get(id)?;
        if revision < observed.revision || generation.is_some() && self.generation != generation {
            return Some(observed.value);
        }
        let value = ArchiveValue::read(item).unwrap_or(observed.value);
        self.set_archive(id, ArchiveObservation { value, revision });
        Some(value)
    }

    pub(crate) fn project_archive_changes(&mut self, id: &str, changes: &mut [Change]) {
        let Some(observed) = self.archives.get(id).copied() else {
            return;
        };
        let Some(entry) = self.sessions.get_mut(id) else {
            return;
        };
        // Channel patches can arrive after a lobby acknowledgement. Neither they nor snapshots
        // order archive decisions against that reply. Keep the receipt or later listing while
        // letting the stream's other fields and watermark advance normally.
        let value = observed.value.json();
        entry.state["session"]["archivedAt"] = value.clone();
        for change in changes {
            if let Change::SessionPatched { patch, .. } = change {
                for operation in patch.iter_mut().filter(|op| is_archive_patch(op)) {
                    *operation = archive_patch(&value);
                }
            }
        }
    }

    pub(crate) fn mark_interrupted(&mut self, session_id: &str, turn_ids: &[String]) -> Applied {
        let Some(entry) = self.sessions.get_mut(session_id) else {
            return Applied::default();
        };
        let mut marked = Vec::new();
        if let Some(Value::Array(turns)) = entry.state.get_mut("turns") {
            for turn in turns.iter_mut() {
                let Some(id) = turn.get("id").and_then(Value::as_str).map(str::to_owned) else {
                    continue;
                };
                if !turn_ids.contains(&id) || turn["status"] == "interrupted" {
                    continue;
                }
                turn["status"] = Value::from("interrupted");
                marked.push(turn.clone());
                entry.interrupted_turns.push(id.clone());
                entry.anomalies.record(
                    AnomalyKind::InterruptedTurn,
                    None,
                    format!("turn {id} was cut off by a server restart; marked interrupted"),
                );
            }
        }
        let active_marked = entry
            .state
            .pointer("/session/status/activeTurnId")
            .and_then(Value::as_str)
            .is_some_and(|active| marked.iter().any(|turn| turn["id"] == active));
        let mut changes: Vec<Change> = marked
            .into_iter()
            .map(|turn| Change::TurnUpserted {
                session_id: session_id.to_owned(),
                turn,
            })
            .collect();
        if active_marked && let Some(session) = entry.state.get_mut("session") {
            let patch = vec![
                serde_json::json!({"op":"replace", "path":"/status", "value":{"type":"idle"}}),
            ];
            if crate::patch::apply_patch(session, &patch).is_ok() {
                changes.push(Change::SessionPatched {
                    session_id: session_id.to_owned(),
                    patch,
                });
            }
        }
        self.emit_all(changes)
    }

    pub(crate) fn note_accepted_turn(&mut self, session_id: &str, turn: &Value) -> Applied {
        let Some(id) = turn
            .get("id")
            .and_then(Value::as_str)
            .filter(|_| turn["status"] == "in_progress")
        else {
            return Applied::default();
        };
        let Some(entry) = self.sessions.get_mut(session_id) else {
            return Applied::default();
        };
        if !entry.state.get("turns").is_some_and(Value::is_array) {
            entry.state["turns"] = Value::Array(Vec::new());
        }
        let Some(turns) = entry.state["turns"].as_array_mut() else {
            return Applied::default();
        };
        if turns.iter().any(|t| t["id"] == id) {
            return Applied::default();
        }
        turns.push(turn.clone());
        entry.accepted_turn = Some(id.to_owned());
        let mut changes = Vec::new();
        if let Some(session) = entry.state.get_mut("session")
            && session["status"]["type"] == "idle"
        {
            let patch = vec![
                serde_json::json!({"op":"add", "path":"/status/activeTurnId", "value":id}),
                serde_json::json!({"op":"replace", "path":"/status/type", "value":"running"}),
            ];
            if crate::patch::apply_patch(session, &patch).is_ok() {
                changes.push(Change::SessionPatched {
                    session_id: session_id.to_owned(),
                    patch,
                });
            }
        }
        changes.push(Change::TurnUpserted {
            session_id: session_id.to_owned(),
            turn: turn.clone(),
        });
        self.emit_all(changes)
    }

    pub(crate) fn load(&mut self, mut state: Value, kind: LoadKind) -> Result<Applied, LoadError> {
        let sid = session_id_of(&state)
            .ok_or(LoadError::MissingSessionId)?
            .to_owned();
        if let Some(observed) = self.archives.get(&sid) {
            state["session"]["archivedAt"] = observed.value.json();
        }
        crate::reducer::strip_history_browser_receipts(&mut state);
        let (mut replay, interrupted) = self.adopt(&sid, state, kind);
        let mut out = self.emit_all(vec![Change::Replaced {
            session_id: sid.clone(),
        }]);
        let marked: Vec<Change> = interrupted
            .into_iter()
            .map(|turn| Change::TurnUpserted {
                session_id: sid.clone(),
                turn,
            })
            .collect();
        out.changes.extend(self.emit_all(marked).changes);
        replay.sort_by_key(|n| n.params.get("eventId").and_then(Value::as_u64));
        replay.dedup_by_key(|n| n.params.get("eventId").and_then(Value::as_u64));
        for n in replay {
            if let Some(entry) = self.sessions.get_mut(&sid) {
                let mut applied = entry.apply_event(n);
                self.project_archive_changes(&sid, &mut applied.changes);
                out.changes.extend(self.emit_all(applied.changes).changes);
                out.actions.extend(applied.actions);
            }
        }
        if let Some(entry) = self.sessions.get_mut(&sid)
            && std::mem::take(&mut entry.reread_later)
            && !entry.resync_pending
        {
            out.actions.push(Action::NeedsResync {
                session_id: sid.clone(),
                reason: "held events past a hole were dropped; one delayed re-read".to_owned(),
                delayed: true,
            });
        }
        if kind == LoadKind::Read
            && let Some(entry) = self.sessions.get_mut(&sid)
            && !entry.resync_pending
        {
            entry.anomalies.recover_patches_through(entry.last_event_id);
        }
        Ok(out)
    }

    /// Installs `state` for `sid` (new entry or wholesale replacement). Returns the buffered or
    /// logged events to replay and the turns marked interrupted.
    fn adopt(
        &mut self,
        sid: &str,
        state: Value,
        kind: LoadKind,
    ) -> (Vec<Notification>, Vec<Value>) {
        let mut replay = self.take_pending(sid);
        let early_runtime = self.take_pending_runtime(sid);
        let origins = self
            .pending_turn_generations
            .remove(sid)
            .unwrap_or_default();
        let Some(entry) = self.sessions.get_mut(sid) else {
            let mut entry = SessionEntry::new(state, kind == LoadKind::New);
            entry.generation = self.publishing_generation;
            entry.turn_generations = origins;
            // A runtime that arrived before the load folds in now (the snapshot that follows the load carries it).
            if early_runtime.is_some() {
                entry.runtime = early_runtime;
                let _ = entry.fold_runtime_into_session();
            }
            let mark = entry.last_event_id;
            replay.retain(|n| n.params.get("eventId").and_then(Value::as_u64) > Some(mark));
            self.sessions.insert(sid.to_owned(), entry);
            return (replay, Vec::new());
        };
        if self.publishing_generation.is_some() {
            entry.generation = self.publishing_generation;
        }
        for (turn, generation) in origins {
            entry.turn_generations.entry(turn).or_insert(generation);
        }
        let mut previous_turns = entry
            .state
            .get("turns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if kind == LoadKind::Resume
            && let Some(generation) = self.publishing_generation
        {
            previous_turns.retain(|turn| {
                turn["id"]
                    .as_str()
                    .and_then(|id| entry.turn_generations.get(id))
                    .is_some_and(|origin| *origin < generation)
            });
        }
        let next = match kind {
            LoadKind::Read => merged_read(entry, state),
            LoadKind::Resume => {
                let mut state = state;
                retain_history_prefix(&entry.state, &mut state);
                if let Some(generation) = self.publishing_generation {
                    crate::generation::preserve_live_turns(entry, &mut state, generation);
                }
                state
            }
            LoadKind::New | LoadKind::Replace => state,
        };
        if matches!(kind, LoadKind::New | LoadKind::Replace) {
            entry.history_paging.truncated = false;
        }
        replay.extend(entry.replace_state(next, self.publishing_generation.is_some()));
        let _ = entry.fold_runtime_into_session();
        let interrupted = if kind == LoadKind::Resume {
            entry.mark_interrupted(&previous_turns)
        } else {
            Vec::new()
        };
        (replay, interrupted)
    }
}

fn archive_patch(value: &Value) -> Value {
    serde_json::json!({"op":"add", "path":"/archivedAt", "value":value})
}

fn is_archive_patch(operation: &Value) -> bool {
    operation["path"] == "/archivedAt"
}

/// A read can be overtaken by a notification while its request is in flight. Keep the
/// newer local state and sequence; the older read can still contribute verified history and
/// turn prefixes, but its other fields cannot overwrite newer observations.
fn merged_read(entry: &SessionEntry, state: Value) -> Value {
    let read_id = state.get("eventId").and_then(Value::as_u64).unwrap_or(0);
    if read_id < entry.last_event_id {
        let mut live = entry.state.clone();
        let first_history_page = live.get("history").is_none_or(Value::is_null)
            && state.get("history").is_some_and(Value::is_array);
        let (turns, _) = merge_suffix(
            state.get("turns").unwrap_or(&Value::Null),
            live.get("turns").unwrap_or(&Value::Null),
        );
        retain_history_prefix(&state, &mut live);
        if first_history_page {
            live["historyBeforeCursor"] = state
                .get("historyBeforeCursor")
                .cloned()
                .unwrap_or(Value::Null);
        }
        live["turns"] = turns;
        live["eventId"] = Value::from(entry.last_event_id);
        live
    } else {
        merged_with_prefix(&entry.state, state)
    }
}

#[cfg(test)]
mod copy_sequence_tests {
    use serde_json::json;

    use crate::{LoadKind, Notification, SessionStore};

    #[test]
    fn read_of_deferred_copy_setup_preserves_the_observed_sequence() {
        let store = SessionStore::new();
        let state = json!({"session":{"id":"copy", "harness":"unified", "createdAt":1000,
            "bumpedAt":1000, "cwd":"/main", "status":{"type":"idle"}}, "eventId":0,
            "turns":[], "history":[]});
        let _ = store.load(state.clone(), LoadKind::New).unwrap();
        let _ = store.apply(Notification::new(
            "session/updated",
            json!({"sessionId":"copy",
            "eventId":1, "patch":[{"op":"replace", "path":"/cwd", "value":"/copy"}]}),
        ));
        let mut read = state;
        read["session"]["cwd"] = json!("/copy");
        let _ = store.load(read, LoadKind::Read).unwrap();
        let second = store.apply(Notification::new(
            "session/updated",
            json!({"sessionId":"copy",
            "eventId":2, "patch":[{"op":"replace", "path":"/cwd", "value":"/copy"}]}),
        ));
        assert!(second.actions.is_empty(), "{second:?}");
        let view = store.view("copy").unwrap();
        assert_eq!(view.anomalies.event_gaps, 0);
        assert_eq!(view.last_event_id, 2);
    }

    #[test]
    fn stale_read_during_a_turn_cannot_erase_an_observed_event() {
        let store = SessionStore::new();
        let state = json!({"session":{"id":"editor", "harness":"unified", "createdAt":1000,
            "bumpedAt":2000, "status":{"type":"running"}}, "eventId":6294,
            "turns":[{"id":"turn", "status":"in_progress"}], "history":[]});
        let _ = store.load(state.clone(), LoadKind::New).unwrap();
        let _ = store.apply(Notification::new(
            "session/updated",
            json!({"sessionId":"editor",
            "eventId":6295, "patch":[{"op":"replace", "path":"/status/type", "value":"idle"}]}),
        ));
        let _ = store.load(state, LoadKind::Read).unwrap();
        assert_eq!(
            store.view("editor").unwrap().state["session"]["status"]["type"],
            "idle"
        );
        let next = store.apply(Notification::new(
            "session/updated",
            json!({"sessionId":"editor",
            "eventId":6296, "patch":[{"op":"replace", "path":"/status/type", "value":"running"}]}),
        ));
        assert!(next.actions.is_empty(), "{next:?}");
        let _ = store
            .load(
                json!({"session":{"id":"browser-chat", "harness":"unified", "createdAt":1000,
                    "bumpedAt":2000, "status":{"type":"idle"}}, "eventId":0,
                    "turns":[], "history":[]}),
                LoadKind::New,
            )
            .unwrap();
        for event_id in 6297..=7417 {
            let applied = store.apply(Notification::new(
                "session/updated",
                json!({"sessionId":"editor", "eventId":event_id,
                    "patch":[{"op":"replace", "path":"/status/type", "value":"running"}]}),
            ));
            assert!(applied.actions.is_empty(), "event {event_id}: {applied:?}");
            if event_id == 7000 {
                let other = store.apply(Notification::new(
                    "session/updated",
                    json!({"sessionId":"browser-chat", "eventId":1,
                        "patch":[{"op":"replace", "path":"/status/type", "value":"running"}]}),
                ));
                assert!(other.actions.is_empty(), "{other:?}");
            }
        }
        let view = store.view("editor").unwrap();
        assert_eq!(view.anomalies.event_gaps, 0);
        assert_eq!(view.last_event_id, 7417);
        assert_eq!(view.state["session"]["status"]["type"], "running");
        let other = store.view("browser-chat").unwrap();
        assert_eq!(other.last_event_id, 1);
        assert_eq!(other.anomalies.event_gaps, 0);
    }

    #[test]
    fn stale_history_page_keeps_its_prefix_without_rewinding_live_state() {
        let store = SessionStore::new();
        let state = json!({"session":{"id":"editor", "harness":"unified", "createdAt":1000,
            "bumpedAt":2000, "status":{"type":"running"}}, "eventId":4,
            "turns":[], "history":[{"id":"middle"}]});
        let _ = store.load(state.clone(), LoadKind::New).unwrap();
        let _ = store.apply(Notification::new(
            "history/entryAdded",
            json!({"sessionId":"editor",
            "eventId":5, "entry":{"id":"new"}}),
        ));
        let mut read = state;
        read["history"] = json!([{"id":"old"}, {"id":"middle"}]);
        let projected = store.project_read(read.clone());
        assert_eq!(projected["eventId"], 5);
        assert_eq!(
            projected["history"],
            json!([{"id":"old"}, {"id":"middle"}, {"id":"new"}])
        );
        let _ = store.load(read, LoadKind::Read).unwrap();
        let view = store.view("editor").unwrap();
        assert_eq!(view.last_event_id, 5);
        assert_eq!(
            view.state["history"],
            json!([{"id":"old"}, {"id":"middle"}, {"id":"new"}])
        );
    }

    #[test]
    fn stale_read_with_first_history_page_keeps_its_cursor() {
        let store = SessionStore::new();
        let state = json!({"session":{"id":"editor", "harness":"unified", "createdAt":1000,
            "bumpedAt":2000, "status":{"type":"running"}}, "eventId":4,
            "turns":[], "history":null, "historyBeforeCursor":null});
        let _ = store.load(state.clone(), LoadKind::New).unwrap();
        let _ = store.apply(Notification::new(
            "session/updated",
            json!({"sessionId":"editor", "eventId":5,
                "patch":[{"op":"replace", "path":"/status/type", "value":"idle"}]}),
        ));
        let mut read = state;
        read["history"] = json!([{"id":"old"}]);
        read["historyBeforeCursor"] = json!("before-old");
        let projected = store.project_read(read.clone());
        assert_eq!(projected["history"], json!([{"id":"old"}]));
        assert_eq!(projected["historyBeforeCursor"], "before-old");
        let _ = store.load(read, LoadKind::Read).unwrap();
        let view = store.view("editor").unwrap();
        assert_eq!(view.state["history"], json!([{"id":"old"}]));
        assert_eq!(view.state["historyBeforeCursor"], "before-old");
        assert_eq!(view.state["session"]["status"]["type"], "idle");
        assert_eq!(view.last_event_id, 5);
    }
}

#[cfg(test)]
#[path = "lifecycle_archive_tests.rs"]
mod archive_tests;
