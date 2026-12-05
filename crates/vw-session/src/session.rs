//! One session's state of record plus the bookkeeping the store needs around it.
//!
//! Responsibility: own a session's wire-JSON `PublicSessionState`, its event watermark, resync and
//! local-only flags, anomaly log and a short log of recent events (for replay after a reload).
//! Also the state-level helpers shared by load and snapshot: suffix merge and interrupted-turn
//! marking. Event reduction lives in `reducer`.
//! Depends on: `anomaly`, `change`, `serde_json`. Called by: `store`, `reducer`.
//! Invariant: `last_event_id` is the watermark of `state`; events are applied strictly in
//! contiguous order, and nothing is applied while `resync_pending` is set.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};

use crate::anomaly::{Anomalies, AnomalyKind};
use crate::change::{Change, Notification, SessionView};
use crate::patch::apply_patch;

/// How many recent event notifications each session keeps for replay after a `load`.
pub(crate) const EVENT_LOG_CAP: usize = 1024;

/// The owned state of one session. Fields are crate-private; outside code gets [`SessionView`].
#[derive(Debug)]
pub(crate) struct SessionEntry {
    pub(crate) history_paging: crate::history::HistoryPaging,
    pub(crate) state: Value,
    /// Generation of the most recent state operation, independent of turn origin.
    pub(crate) generation: Option<u64>,
    pub(crate) last_event_id: u64,
    pub(crate) local_only: bool,
    pub(crate) resync_pending: bool,
    pub(crate) interrupted_turns: Vec<String>,
    /// Producing generation of turns observed on a channel or in accepted replies.
    pub(crate) turn_generations: BTreeMap<String, u64>,
    pub(crate) anomalies: Anomalies,
    pub(crate) runtime: Option<Value>,
    /// Recent event notifications in arrival order (applied or held back), newest last.
    pub(crate) log: VecDeque<Notification>,
    /// Tagged arrivals, including duplicates that may belong to a new resume numbering.
    pub(crate) resume_log: VecDeque<(u128, Notification)>,
    /// The last history entry an update arrived for before its add (`reducer::on_entry_updated`); one resync per
    /// entry, so an entry the reloaded state still lacks cannot start a resync per streamed update.
    pub(crate) resynced_for_entry: Option<String>,
    /// The last read that found a hole before a held event: (its watermark, the first event past the hole). A
    /// second read with the same pair cannot help (see [`Self::replace_state`]).
    pub(crate) hole_read: Option<(u64, u64)>,
    /// Set when a read dropped held events past a hole: the load asks for ONE delayed re-read.
    pub(crate) reread_later: bool,
    /// A turn listed from Vibe's `turn/start` reply before any event of Vibe's named it
    /// (`SessionStore::note_accepted_turn`); cleared when Vibe reports that turn or the state is replaced.
    pub(crate) accepted_turn: Option<String>,
    pub(crate) subagent_stop: Option<crate::subagent_stop::SubagentStopNotice>,
}

/// Reads `state.eventId` as an unsigned integer (0 when absent: a fresh session has none).
fn watermark(state: &Value) -> u64 {
    state.get("eventId").and_then(Value::as_u64).unwrap_or(0)
}

impl SessionEntry {
    /// Adopts `state` as a brand-new entry.
    pub(crate) fn new(state: Value, local_only: bool) -> Self {
        Self {
            history_paging: crate::history::HistoryPaging::default(),
            last_event_id: watermark(&state),
            state,
            generation: None,
            local_only,
            resync_pending: false,
            interrupted_turns: Vec::new(),
            turn_generations: BTreeMap::new(),
            anomalies: Anomalies::default(),
            runtime: None,
            log: VecDeque::new(),
            resume_log: VecDeque::new(),
            resynced_for_entry: None,
            hole_read: None,
            reread_later: false,
            accepted_turn: None,
            subagent_stop: None,
        }
    }

    /// True when the session lists no turn of Vibe's own: none at all, or only the one accepted from a
    /// `turn/start` reply whose events have not arrived.
    pub(crate) fn no_reported_turn(&self) -> bool {
        self.state["turns"].as_array().is_some_and(|turns| {
            turns.iter().all(|t| {
                t["id"].as_str().is_some() && t["id"].as_str() == self.accepted_turn.as_deref()
            })
        })
    }

    /// Session id of the held state.
    pub(crate) fn id(&self) -> &str {
        self.state
            .pointer("/session/id")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// Copies the entry into a public view.
    pub(crate) fn view(&self) -> SessionView {
        let mut state = self.state.clone();
        if self.history_paging.truncated {
            state["historyTruncated"] = Value::Bool(true);
        }
        if let Some(notice) = &self.subagent_stop {
            notice.project(self.id(), &mut state);
        }
        SessionView {
            history_version: self.history_paging.version,
            session_id: self.id().to_owned(),
            state,
            generation: self.generation,
            last_event_id: self.last_event_id,
            local_only: self.local_only,
            resync_pending: self.resync_pending,
            interrupted_turns: self.interrupted_turns.clone(),
            turn_generations: self.turn_generations.clone(),
            anomalies: self.anomalies.counts(),
        }
    }

    /// Remembers an event notification for later replay, dropping the oldest beyond the cap.
    pub(crate) fn remember(&mut self, n: Notification) {
        if self.log.len() == EVENT_LOG_CAP {
            self.log.pop_front();
        }
        self.log.push_back(n);
    }

    pub(crate) fn remember_resume_arrival(&mut self, serial: u128, notification: Notification) {
        if self.resume_log.len() == EVENT_LOG_CAP {
            self.resume_log.pop_front();
        }
        self.resume_log.push_back((serial, notification));
    }

    /// Replaces the state wholesale (resync, resume, compaction in place) and clears the resync
    /// flag. Returns the logged events newer than the new watermark, sorted and de-duplicated,
    /// for the caller to replay. Mirrors `ClientProjection._replace_state`.
    ///
    /// Legacy untagged resumes may reset numbering, so a backwards watermark drops their log.
    /// A tagged producer's log was cleared at admission and belongs to this same numbering; a
    /// delayed snapshot must replay it even when its watermark is behind the live stream.
    pub(crate) fn replace_state(&mut self, state: Value, tagged: bool) -> Vec<Notification> {
        self.reset_history(&state);
        let previous = self.last_event_id;
        self.last_event_id = watermark(&state);
        if !tagged && self.last_event_id < previous {
            self.log.clear();
        }
        self.state = state;
        self.accepted_turn = None;
        self.resync_pending = false;
        let mark = self.last_event_id;
        let mut backlog: Vec<(u64, Notification)> = self
            .log
            .drain(..)
            .filter_map(|n| {
                let id = n.params.get("eventId").and_then(Value::as_u64)?;
                (id > mark).then_some((id, n))
            })
            .collect();
        backlog.sort_by_key(|(id, _)| *id);
        backlog.dedup_by_key(|(id, _)| *id);
        // A held event past a hole (an event between the watermark and it never arrived) re-opens the gap when
        // replayed, which asks for another read: right while Vibe's read is merely behind the live stream (the
        // next read catches up). Re-opening the same gap on every lagging read would spend the resync
        // budget until the session paused (`ResyncPaused`). So: the first read
        // that finds a given hole replays as before; a second read that answers the same watermark for the same
        // held event cannot help, and only the run continuing the watermark is replayed (the rest is dropped;
        // the next live event continues the stream or asks for a fresh read).
        let contiguous = backlog
            .iter()
            .zip(mark + 1..)
            .take_while(|((id, _), want)| id == want)
            .count();
        let hole = backlog.get(contiguous).map(|(id, _)| (mark, *id));
        if hole.is_some() && hole == self.hole_read {
            backlog.truncate(contiguous);
            self.hole_read = None;
            // Safety net: one later read can still catch up after two lagging reads.
            self.reread_later = true;
        } else {
            self.hole_read = hole;
        }
        backlog.into_iter().map(|(_, n)| n).collect()
    }

    /// Folds the active runtime model, and for unified sessions the thinking setting and the
    /// active agent, into the session.
    /// Legacy sessions keep their native effort: their null does not mean thinking is off.
    pub(crate) fn fold_runtime_into_session(&mut self) -> Option<Change> {
        let runtime = self.runtime.as_ref()?;
        let session = self.state.get_mut("session")?;
        let patch = runtime_patch(session, runtime);
        if patch.is_empty() {
            return None;
        }
        apply_patch(session, &patch).ok()?;
        Some(Change::SessionPatched {
            session_id: self.id().to_owned(),
            patch,
        })
    }

    /// Marks turns that were `in_progress` in `previous_turns` but are absent from the current
    /// state as `interrupted`, so a turn the user saw running never just disappears.
    /// A turn the server still reports in any status is left to the server. Returns the new
    /// turn objects so the caller can fan them out.
    pub(crate) fn mark_interrupted(&mut self, previous_turns: &[Value]) -> Vec<Value> {
        let mut marked = Vec::new();
        for old in previous_turns {
            let (Some(id), Some("in_progress")) = (
                old.get("id").and_then(Value::as_str),
                old.get("status").and_then(Value::as_str),
            ) else {
                continue;
            };
            let known = self
                .state
                .get("turns")
                .and_then(Value::as_array)
                .is_some_and(|t| {
                    t.iter()
                        .any(|x| x.get("id").and_then(Value::as_str) == Some(id))
                });
            if known {
                continue;
            }
            let mut turn = old.clone();
            turn["status"] = Value::from("interrupted");
            match self.state.get_mut("turns") {
                Some(Value::Array(turns)) => turns.push(turn.clone()),
                _ => self.state["turns"] = Value::Array(vec![turn.clone()]),
            }
            self.interrupted_turns.push(id.to_owned());
            self.anomalies.record(
                AnomalyKind::InterruptedTurn,
                None,
                format!("turn {id} was running before the resume and is gone; marked interrupted"),
            );
            marked.push(turn);
        }
        marked
    }
}

/// Ids of `items` (history entries or turns) in order; items without a string id yield `""`.
fn ids(items: &[Value]) -> Vec<&str> {
    items
        .iter()
        .map(|i| i.get("id").and_then(Value::as_str).unwrap_or_default())
        .collect()
}

/// Keeps an already-loaded prefix in front of a newer page `current` (a snapshot, read or resume returns
/// only the latest page). Port of `events.py _merge_snapshot_suffix`. Returns the merged list and
/// whether a non-empty prefix was preserved.
pub(crate) fn merge_suffix(previous: &Value, current: &Value) -> (Value, bool) {
    let (Some(prev), Some(cur)) = (previous.as_array(), current.as_array()) else {
        return (
            if current.is_null() {
                previous.clone()
            } else {
                current.clone()
            },
            false,
        );
    };
    if prev.is_empty() || cur.is_empty() {
        return (current.clone(), false);
    }
    let first = cur[0].get("id").and_then(Value::as_str).unwrap_or_default();
    let Some(start) = ids(prev).iter().position(|id| *id == first) else {
        return (current.clone(), false);
    };
    let overlap = &prev[start..];
    if overlap.len() > cur.len() || ids(overlap) != ids(&cur[..overlap.len()]) {
        return (current.clone(), false);
    }
    let mut merged = prev[..start].to_vec();
    merged.extend(cur.iter().cloned());
    (Value::Array(merged), start > 0)
}

/// Keeps only the verified history prefix and its cursor. Resume uses this without retaining old
/// turns or transient observations, so missing running turns can still be marked interrupted.
pub(crate) fn retain_history_prefix(previous: &Value, next: &mut Value) {
    let (history, kept) = merge_suffix(
        previous.get("history").unwrap_or(&Value::Null),
        next.get("history").unwrap_or(&Value::Null),
    );
    if kept {
        next["historyBeforeCursor"] = previous
            .get("historyBeforeCursor")
            .cloned()
            .unwrap_or(Value::Null);
    }
    next["history"] = history;
}

/// Builds the state to adopt when a same-session snapshot or read arrives: the new state with
/// the already-loaded history/turn prefix retained (`_apply_snapshot`).
pub(crate) fn merged_with_prefix(previous: &Value, mut next: Value) -> Value {
    retain_observations(previous, &mut next);
    let (turns, _) = merge_suffix(
        previous.get("turns").unwrap_or(&Value::Null),
        next.get("turns").unwrap_or(&Value::Null),
    );
    // A page requested without history carries `history: null` and an empty `activeCallbacks`
    // Keep what we know instead of closing callbacks that are still open.
    if next.get("history").is_none_or(Value::is_null) {
        next["activeCallbacks"] = previous
            .get("activeCallbacks")
            .cloned()
            .unwrap_or_else(|| json!([]));
    }
    retain_history_prefix(previous, &mut next);
    next["turns"] = turns;
    next
}

/// Runtime values omitted from session events by the unified server.
///
/// `agent` and `approvalPolicy`: a unified read carries the agent identity and access policy the chat runs on,
/// while Vibe's turn-start `session/updated` can replace them with null. Vibe's own client restores both from
/// runtime (`client_state.py apply_runtime`). Legacy sessions keep their own reads' values.
fn runtime_patch(session: &Value, runtime: &Value) -> Vec<Value> {
    let mut patch = Vec::new();
    for (key, path) in [
        ("model", "/config/activeModel/alias"),
        ("reasoningEffort", "/config/activeModel/thinking"),
        ("agent", "/activeAgent"),
        ("approvalPolicy", "/activeApprovalPolicy"),
    ] {
        if key != "model" && session["harness"] != "unified" {
            continue;
        }
        let wanted = |v: &&Value| {
            if key == "agent" || key == "approvalPolicy" {
                v.is_object()
            } else {
                v.is_string()
            }
        };
        if let Some(value) = runtime.pointer(path).filter(wanted)
            && session.get(key) != Some(value)
        {
            patch.push(json!({"op":"add", "path":format!("/{key}"), "value":value}));
        }
    }
    patch
}

/// Keeps observations that native read pages omit, without replacing their authoritative entries.
fn retain_observations(previous: &Value, next: &mut Value) {
    if next["session"].get("stats").is_none()
        && let Some(stats) = previous["session"].get("stats")
    {
        next["session"]["stats"] = stats.clone();
    }
    if next["session"].get("contextFill").is_none()
        && let Some(fill) = previous["session"].get("contextFill")
    {
        next["session"]["contextFill"] = fill.clone();
    }
    if next["session"]["workspaceRoots"]
        .as_array()
        .is_some_and(Vec::is_empty)
        && let Some(roots) = previous["session"]["workspaceRoots"]
            .as_array()
            .filter(|r| !r.is_empty())
    {
        next["session"]["workspaceRoots"] = Value::Array(roots.clone());
    }
    let (Some(before), Some(history)) = (
        previous["history"].as_array(),
        next["history"].as_array_mut(),
    ) else {
        return;
    };
    // Closed approvals are transient in native reads. Retain them at their observed position next to an
    // entry the read still contains; never resurrect an entry after a rewind/replacement.
    for (at, entry) in before.iter().enumerate() {
        if entry["type"] != "callback"
            || entry.pointer("/state/status").and_then(Value::as_str) == Some("open")
            || history.iter().any(|e| e["id"] == entry["id"])
        {
            continue;
        }
        if let Some(after) = before[at + 1..]
            .iter()
            .find_map(|known| history.iter().position(|e| e["id"] == known["id"]))
        {
            history.insert(after, entry.clone());
        } else if let Some(prior) = before[..at]
            .iter()
            .rev()
            .find_map(|known| history.iter().position(|e| e["id"] == known["id"]))
        {
            history.insert(prior + 1, entry.clone());
        }
    }
}

#[cfg(test)]
mod vibe_314_policy_tests {
    use super::runtime_patch;
    use serde_json::json;

    #[test]
    fn unified_runtime_restores_the_session_policy_after_a_null_update() {
        let session = json!({"harness":"unified", "agent":null, "approvalPolicy":null});
        let runtime = json!({"activeAgent":{"name":"default"},
            "activeApprovalPolicy":{"name":"ask"}});
        let patch = runtime_patch(&session, &runtime);
        assert!(
            patch
                .iter()
                .any(|op| op["path"] == "/approvalPolicy" && op["value"]["name"] == "ask"),
            "{patch:?}"
        );
    }
}
