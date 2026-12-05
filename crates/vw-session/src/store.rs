//! `SessionStore`: the shared handle through which the Rust core reads and updates session state.
//!
//! Responsibility: route notifications to the right session (buffering events that arrive before
//! their session is loaded), publish every resulting change to subscribers, and expose read views.
//! Load, handoff, local-only and listing logic is in `lifecycle`; per-event rules in `reducer`.
//! Depends on: `session`, `fanout`, `change`. Called by: the transport pump (writes), `vw-gate`,
//! the UI bridge and Debug API (reads / subscriptions).
//! Concurrency: all state sits behind one mutex; every method holds it only for in-memory work
//! (no I/O, no waiting on subscribers), so `apply` can never block on a slow consumer.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use serde_json::Value;

use crate::anomaly::Anomalies;
use crate::change::{Applied, Change, Notification, SessionView};
use crate::fanout::{Delivery, SubShared, Subscription};
use crate::lifecycle::ArchiveObservation;
use crate::session::{EVENT_LOG_CAP, SessionEntry};

/// Most sessions whose early events are buffered while the session itself is not loaded yet.
const MAX_PENDING_SESSIONS: usize = 32;

/// Shared, cheaply clonable store handle.
#[derive(Clone, Default)]
pub struct SessionStore {
    inner: Arc<Mutex<Inner>>,
}

/// Holds the store admission lock while a caller checks and records producer-scoped state.
pub struct GenerationGuard<'a> {
    inner: MutexGuard<'a, Inner>,
}

impl GenerationGuard<'_> {
    /// Highest producer generation admitted to this store.
    #[must_use]
    pub fn generation(&self) -> Option<u64> {
        self.inner.generation
    }

    /// Copies a session under the same admission lock as the generation check.
    #[must_use]
    pub fn view(&self, session_id: &str) -> Option<SessionView> {
        self.inner.sessions.get(session_id).map(SessionEntry::view)
    }
}

#[derive(Default)]
pub(crate) struct Inner {
    pub(crate) sessions: BTreeMap<String, SessionEntry>,
    /// Archive metadata accepted after a confirmed local RPC, kept separately from stale read snapshots.
    pub(crate) archives: BTreeMap<String, ArchiveObservation>,
    pub(crate) archive_revision: u128,
    /// Highest producer generation admitted to this store.
    pub(crate) generation: Option<u64>,
    /// Generation attached to changes published during one tagged store operation.
    pub(crate) publishing_generation: Option<u64>,
    /// Monotonic arrival serial, independent of producer event numbering.
    pub(crate) event_serial: u128,
    /// Events for sessions not loaded yet (the notification can overtake the `session/start`
    /// response), replayed by `load`. Bounded per session and in session count.
    pub(crate) pending: BTreeMap<String, VecDeque<Notification>>,
    /// The latest `runtime/updated` snapshot of a session not loaded yet (Vibe sends it right after a lifecycle
    /// reply, which the load follows only after the core's own awaits), applied by `load`. Bounded with `pending`.
    pending_runtime: BTreeMap<String, Value>,
    pub(crate) pending_turn_generations: BTreeMap<String, BTreeMap<String, u64>>,
    pending_order: VecDeque<String>,
    subs: Vec<Weak<SubShared>>,
    /// Subscribers that received something during the current call, to wake after unlock.
    touched: Vec<Arc<SubShared>>,
}

impl SessionStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Holds admission still through a short producer-fenced write.
    ///
    /// The core's lock order is Stops -> store. Never acquire Stops while holding this guard,
    /// and never call another store operation while it is held.
    #[must_use]
    pub fn generation_guard(&self) -> GenerationGuard<'_> {
        GenerationGuard { inner: self.lock() }
    }

    /// Runs `f` under the lock, then wakes touched subscribers after the lock is released.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let (result, touched) = {
            let mut g = self.lock();
            let r = f(&mut g);
            (r, std::mem::take(&mut g.touched))
        };
        for sub in touched {
            sub.wake();
        }
        result
    }

    /// Feeds one server notification. Session-scoped events update the state of record;
    /// `runtime/updated`, `turn/retrying`, warnings and auth notices become [`Change`]s only.
    /// Unknown methods without an `eventId` are ignored (the protocol may grow).
    #[must_use = "actions in the result must be carried out"]
    pub fn apply(&self, n: Notification) -> Applied {
        self.with(|inner| inner.apply(n))
    }

    /// Copy of one session's state and bookkeeping.
    #[must_use]
    pub fn view(&self, session_id: &str) -> Option<SessionView> {
        self.lock().sessions.get(session_id).map(SessionEntry::view)
    }

    /// Copies of every session, ordered by id.
    #[must_use]
    pub fn views(&self) -> Vec<SessionView> {
        self.views_scoped(None)
    }

    /// Copies only the followed session, or every session when no id is given.
    #[must_use]
    pub fn views_scoped(&self, session_id: Option<&str>) -> Vec<SessionView> {
        self.lock().views_scoped(session_id)
    }

    /// Every loaded session's id with its status type (`idle`, `running`, `blocked`,...), without
    /// copying any state: cheap enough to ask every few seconds.
    #[must_use]
    pub fn statuses(&self) -> Vec<(String, String)> {
        self.lock()
            .sessions
            .iter()
            .map(|(id, entry)| {
                let status = entry
                    .state
                    .pointer("/session/status")
                    .map(|s| match s {
                        Value::String(text) => text.clone(),
                        other => other
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                    .unwrap_or_default();
                (id.clone(), status)
            })
            .collect()
    }

    /// The anomaly counters and recent records of one session (the Debug API's anomaly route).
    #[must_use]
    pub fn anomalies(&self, session_id: &str) -> Option<Anomalies> {
        self.lock()
            .sessions
            .get(session_id)
            .map(|e| e.anomalies.clone())
    }

    /// Latest `runtime/updated` snapshot seen for a session.
    #[must_use]
    pub fn runtime(&self, session_id: &str) -> Option<Value> {
        self.lock().sessions.get(session_id)?.runtime.clone()
    }

    /// Observed child identifiers without copying the parent's history.
    #[must_use]
    pub fn child_ids(&self, session_id: &str) -> Vec<String> {
        let inner = self.lock();
        inner
            .sessions
            .get(session_id)
            .into_iter()
            .flat_map(|entry| {
                entry.state["childSessions"]
                    .as_array()
                    .into_iter()
                    .flatten()
            })
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect()
    }

    /// Subscribes: the first items are a snapshot per session, then ordered changes. At most
    /// `capacity` undelivered items are kept; beyond that the subscriber is resnapshotted.
    #[must_use]
    pub fn subscribe(&self, capacity: usize) -> Subscription {
        self.subscribe_scoped(capacity, None)
    }

    /// Subscribes to one session (including future loads) and global notices, or all sessions.
    #[must_use]
    pub fn subscribe_scoped(&self, capacity: usize, session_id: Option<&str>) -> Subscription {
        let shared = Arc::new(SubShared::new(capacity, session_id));
        {
            let mut g = self.lock();
            shared.push_initial(g.views_scoped(session_id));
            g.subs.push(Arc::downgrade(&shared));
        }
        Subscription {
            shared,
            store: self.clone(),
        }
    }

    /// Refills a lagged subscriber with snapshots of followed sessions (see `fanout`).
    pub(crate) fn rebuild_subscriber(&self, shared: &Arc<SubShared>) {
        let g = self.lock();
        shared.rebuild(g.views_scoped(shared.session_id.as_deref()));
    }
}

impl Inner {
    pub(crate) fn clear_generation_pending(&mut self) {
        self.archives.clear();
        self.pending.clear();
        self.pending_runtime.clear();
        self.pending_turn_generations.clear();
        self.pending_order.clear();
    }

    fn views_scoped(&self, session_id: Option<&str>) -> Vec<SessionView> {
        match session_id {
            Some(id) => self
                .sessions
                .get(id)
                .map(SessionEntry::view)
                .into_iter()
                .collect(),
            None => self.sessions.values().map(SessionEntry::view).collect(),
        }
    }

    pub(crate) fn apply(&mut self, n: Notification) -> Applied {
        match n.method.as_str() {
            "runtime/updated" => self.runtime_updated(&n),
            _ if n.params.get("eventId").is_some() && n.params.get("sessionId").is_some() => {
                self.session_event(n)
            }
            "turn/retrying"
            | "warning"
            | "error"
            | "mcp_catalog/authRequired"
            | "connector_catalog/authRequired"
            // the sign-in page address of a connector or server, and a connector sign-in Vibe
            // could not start. Not secrets (state + PKCE challenge); the UI shows them in the link dialog.
            | "connector_catalog/authUrl"
            | "connector_catalog/authFailed"
            | "mcp_catalog/authUrl" => {
                let session_id = n
                    .params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.emit_all(vec![Change::Notice {
                    session_id,
                    method: n.method,
                    params: n.params,
                }])
            }
            _ => Applied::default(),
        }
    }

    /// `runtime/updated`: remember the snapshot and fold its active model and agent into the session.
    ///
    /// The server fills `session.model` and `session.reasoningEffort` from the runtime on its
    /// own, without a `session/updated` event (a read after the first turn can show
    /// `model: "cli-fast"` while the start result and every event had `null`). Vibe's own client
    /// does the same fold (`client_state.py apply_runtime`: `session.model = active_model.alias`,
    /// `session.agent = active_agent`).
    fn runtime_updated(&mut self, n: &Notification) -> Applied {
        let (Some(sid), Some(runtime)) = (
            n.params.get("sessionId").and_then(Value::as_str),
            n.params.get("runtime"),
        ) else {
            return Applied::default();
        };
        let (sid, runtime) = (sid.to_owned(), runtime.clone());
        let mut changes = Vec::new();
        if let Some(entry) = self.sessions.get_mut(&sid) {
            entry.runtime = Some(runtime.clone());
            changes.extend(entry.fold_runtime_into_session());
        } else {
            self.reserve_pending(&sid);
            self.pending_runtime.insert(sid.clone(), runtime.clone());
        }
        changes.push(Change::RuntimeUpdated {
            session_id: sid,
            runtime,
        });
        self.emit_all(changes)
    }

    fn session_event(&mut self, n: Notification) -> Applied {
        let Some(sid) = n
            .params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return Applied::default();
        };
        let Some(entry) = self.sessions.get_mut(&sid) else {
            self.buffer_pending(&sid, n);
            return Applied::default();
        };
        let mut applied = entry.apply_event(n);
        self.project_archive_changes(&sid, &mut applied.changes);
        self.publish(&applied.changes);
        applied
    }

    /// Stores an event for a session that is not loaded, evicting the oldest session's buffer
    /// when too many sessions are waiting.
    fn buffer_pending(&mut self, sid: &str, n: Notification) {
        self.reserve_pending(sid);
        let queue = self.pending.entry(sid.to_owned()).or_default();
        let evicted = if queue.len() == EVENT_LOG_CAP {
            queue.pop_front()
        } else {
            None
        };
        queue.push_back(n);
        if let Some(old) = evicted
            && old.method == "turn/started"
            && let Some(turn) = old.params.pointer("/turn/id").and_then(Value::as_str)
            && !queue.iter().any(|event| {
                event.method == "turn/started"
                    && event.params.pointer("/turn/id").and_then(Value::as_str) == Some(turn)
            })
            && let Some(origins) = self.pending_turn_generations.get_mut(sid)
        {
            origins.remove(turn);
        }
    }

    /// Makes `sid` one of the sessions whose early events and runtime are kept, forgetting the oldest such session
    /// when too many are waiting.
    pub(crate) fn reserve_pending(&mut self, sid: &str) {
        if self.pending_order.iter().any(|s| s == sid) {
            return;
        }
        if self.pending_order.len() >= MAX_PENDING_SESSIONS
            && let Some(old) = self.pending_order.pop_front()
        {
            self.pending.remove(&old);
            self.pending_runtime.remove(&old);
            self.pending_turn_generations.remove(&old);
        }
        self.pending_order.push_back(sid.to_owned());
    }

    /// Takes (and forgets) the buffered events of a session that just became loaded.
    pub(crate) fn take_pending(&mut self, sid: &str) -> Vec<Notification> {
        self.pending_order.retain(|s| s != sid);
        self.pending.remove(sid).map(Vec::from).unwrap_or_default()
    }

    /// Takes (and forgets) the runtime snapshot that arrived before its session was loaded.
    pub(crate) fn take_pending_runtime(&mut self, sid: &str) -> Option<Value> {
        self.pending_runtime.remove(sid)
    }

    /// Publishes `changes` and returns them wrapped as [`Applied`] with no actions.
    pub(crate) fn emit_all(&mut self, changes: Vec<Change>) -> Applied {
        self.publish(&changes);
        Applied {
            changes,
            actions: Vec::new(),
            boundary_generation: None,
            producer_generation: None,
        }
    }

    /// Publishes `changes` to every live subscriber, in order. `Replaced` becomes a snapshot of
    /// the session as it is right now, which is why callers publish before applying anything that
    /// follows the replacement.
    pub(crate) fn publish(&mut self, changes: &[Change]) {
        self.subs.retain(|w| w.strong_count() > 0);
        if self.subs.is_empty() {
            return;
        }
        for change in changes {
            for sub in self.subs.iter().filter_map(Weak::upgrade) {
                if sub
                    .session_id
                    .as_deref()
                    .is_some_and(|id| change.session_id().is_some_and(|changed| changed != id))
                {
                    continue;
                }
                let snapshot = match change {
                    Change::Replaced { session_id } => match self.sessions.get(session_id) {
                        Some(entry) => Some(entry),
                        None => continue,
                    },
                    _ => None,
                };
                if sub.push(|| match snapshot {
                    Some(entry) => Delivery::Snapshot(Box::new(entry.view())),
                    None => match self.publishing_generation {
                        Some(generation) => Delivery::TaggedChange(change.clone(), generation),
                        None => Delivery::Change(change.clone()),
                    },
                }) && !self.touched.iter().any(|t| Arc::ptr_eq(t, &sub))
                {
                    self.touched.push(sub);
                }
            }
        }
    }
}
