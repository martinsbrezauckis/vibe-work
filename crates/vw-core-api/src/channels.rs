//! A channel per active session: which multiplexed channel carries which session, and the
//! routing of every gated request to the right one.
//!
//! One `vibe-app-server` stdio connection has exactly one attached session. `vibe-app-server --multiplex`
//! serves many channels in one process, each its own server with its own attached session, events
//! and callbacks. So every session that is in use
//! gets its own channel; everything else (listing, reading and metadata of stored sessions, config,
//! account, catalogs) goes to the supervisor's lobby channel.
//!
//! Routing (`routing::route`):
//! - `session/start`, `session/continue`: a new channel, bound to the session id of the result
//!   (a second start on a channel would replace its session).
//! - `session/resume`: the session's channel if it has one (re-attach), else a new channel bound on
//!   success. Resuming on a channel that holds another session would replace it, so never done.
//! - `session/delete`: a completed idle session with a live owned channel asks that backend to
//!   delete and release its lease, then closes that channel. Other deletes keep the close-then-lobby route.
//! - any other request naming a session (`sessionId`, or `sourceSessionId` for a fork): that
//!   session's channel when it has one, else the lobby. The lobby can read and change the metadata
//!   of stored sessions; a session open on a channel is answered by the lobby from disk only
//!   (different event numbers, no notification to the owner), so the owner's channel is used.
//!   `callback/result` for a session without a channel (a subagent's card names its child session
//!   but arrives on the parent's channel) goes to the channel the callback arrived on; Vibe answers a child's
//!   callback only on the channel its parent is attached to; the lobby refuses it.
//! - everything else: the lobby.
//! - A result whose `state.session.id` differs from the session it was sent for (a fork that
//!   attaches, a rewind or `/clear` that hands off to a new id) moves the channel to the new id; a
//!   detached fork (`attach: false`) does not (`routing::may_hand_off`).
//!
//! Depends on: vw-supervisor (`open_channel`, `resume_on`, lobby), vw-rpc, `routing`, `plugin_pins` (a reopened
//! chat re-pinned when a pinned plugin was removed). Called by:
//! `transport` (the gate's transport), `pump` (subscriptions, restarts, events), `recovery` (idle
//! close, restore), `dispatch` (view, archive).
//! Invariants:
//! - A session is bound to at most one channel, and a channel to one session.
//! - Opening, resuming into and closing a session's channel are serialized per session (a per-session
//!   async lock); nothing is ever serialized across sessions.
//! - A channel is subscribed (and the subscription handed to the pump) before its first session
//!   request, so no event of the session is missed.
//! - Bindings carry the server generation; a restart drops them all (`reset`). A binding whose
//!   channel is dead counts as no channel (a command then opens one on the new server).
//! - Every live channel has a saved-instruction number (`channels_instructions.rs`): it is written when the channel
//!   opens, from the same Vibe process it keeps the older number, and closing, losing or resetting a channel never
//!   changes it.
//! - A session being restored to its profile (`recovery.rs`) counts as having no channel.
//! - A request that makes Vibe read the project's command servers is checked once more where it is written,
//!   after every wait of the registry (`channels_admit.rs`); a refused one is not written.
//! - A failure of the core itself around a request (session ownership, plugin approvals) is returned as
//!   `RpcError::Local` carrying the core's own `CoreError`, never dressed up as a server answer.
//! - When ownership of a session that this very request created (`session/start`, an attaching
//!   `session/fork`) cannot be claimed, the new session is deleted again before the error is returned,
//!   so it cannot live on as an ordinary kept chat. Resuming, continuing or handing off an existing
//!   session deletes nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};
use vw_platform::sync::LockRecover;

use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use vw_rpc::{Connection, DeathCause, RpcError, Subscription};
use vw_supervisor::{Supervisor, SupervisorError};

#[path = "channels_admit.rs"]
mod admit;
#[path = "channels_children.rs"]
mod children;
#[path = "channels_instructions.rs"]
mod instructions;
#[path = "plugin_pins.rs"]
mod plugin_pins;
#[path = "channels_quiet.rs"]
mod quiet;
#[path = "channels_requests.rs"]
mod requests;
#[path = "channels_resume.rs"]
mod resume;
pub(crate) use resume::{RestoreBinding, RestoreChannel};
#[path = "channels_sweep.rs"]
mod sweep;
#[path = "channels_switch.rs"]
mod switch;
#[cfg(test)]
#[path = "channels_test_peer.rs"]
mod test_peer;

/// Identifies one channel across restarts: (server generation, channel id).
pub(crate) type ChannelKey = (u64, u64);

/// A new subscription or producer boundary, delivered to the pump without blocking admission.
pub(crate) enum Feed {
    Channel { key: ChannelKey, sub: Subscription },
    Boundary(vw_session::Applied),
}

/// One session's channel.
struct Slot {
    conn: Connection,
    key: ChannelKey,
    last_used: Instant,
    /// The Developer-switch generation this channel's runtime is known to follow (`channels_switch.rs`).
    switch_applied: u64,
}

impl Slot {
    fn alive(&self) -> bool {
        self.conn.death().is_none()
    }
}

#[derive(Default)]
struct Inner {
    slots: HashMap<String, Slot>,
    /// A restore owns the exact channel captured by resume, even if another binding replaces it.
    restores: HashMap<String, Weak<Mutex<Option<RestoreBinding>>>>,
    /// CLI histories import under a new id; requests already in flight follow that conversation.
    imported: HashMap<String, String>,
    /// The session each client's main view shows (`Command::ViewSession`), by origin name.
    viewed: BTreeMap<&'static str, String>,
    /// Sessions whose channel should close as soon as they are quiet (archive or runtime refresh).
    close_when_quiet: BTreeSet<String>,
    /// Which saved instructions each chat's loaded copy may have been built with (`channels_instructions.rs`).
    instructions: instructions::State,
}

/// One open channel as the status report shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenChannel {
    pub(crate) session_id: String,
    pub(crate) channel_id: u64,
    pub(crate) idle: Duration,
}

/// The registry of session channels.
pub(crate) struct Channels {
    #[cfg(test)]
    pub(crate) test_transport: Mutex<Option<Arc<crate::history_test_vibe::FakeVibe>>>,
    supervisor: Arc<Supervisor>,
    pub(crate) queue_returns: Arc<crate::queue_return::Returns>,
    store: OnceLock<vw_session::SessionStore>,
    wait: Duration,
    inner: Mutex<Inner>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    feeds: mpsc::UnboundedSender<Feed>,
    /// Sessions being put back in their profile after a resume (`recovery.rs`), with a count of the
    /// flows doing it. They count as having no channel meanwhile.
    restoring: Mutex<HashMap<String, usize>>,
    /// Notifications or callbacks for a session that another channel holds (dropped; must stay 0).
    pub(crate) foreign: AtomicU64,
    /// open callbacks of a session no channel holds, by callback id: the channel id they arrived on. A
    /// subagent's card names the child session but arrives on its parent's channel, and Vibe answers it only there
    /// (`_callback_respond`: the child must belong to the channel's attached session); the lobby refuses it
    /// with "Start, resume, or continue a session". Ids are per server generation: `reset` clears them.
    guest_callbacks: Mutex<HashMap<String, u64>>,
    child_controls: Mutex<HashMap<String, (String, usize)>>,
    /// adds the session's MCP server (with its credential) to every session-opening request,
    /// after the gate. `None` when the agent tools are off.
    agent_tools: Option<Arc<crate::agent_tools::AgentTools>>,
    leases: Arc<crate::session_lease::Leases>,
    plugin_approvals: Arc<crate::plugin_approvals::PluginApprovals>,
    history_loading: Arc<crate::history_loading::HistoryLoading>,
    /// Bumped by each Developer-switch transition that changed command servers (`channels_switch.rs`).
    switch_generation: AtomicU64,
    /// The core that the last check of a project's command servers runs against (`channels_admit.rs`).
    admit_core: admit::Link,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock_or_recover()
}

/// Maps a supervisor failure to the transport's error: no ready server is `Timeout { id: 0 }`, which
/// `CoreError::from_rpc` reports as `serverUnavailable` (same rule as the lobby's).
fn to_rpc(method: &str, wait: Duration, error: SupervisorError) -> RpcError {
    match error {
        SupervisorError::Rpc(error) => error,
        SupervisorError::Handshake { source, .. } => *source,
        _ => RpcError::Timeout {
            method: method.to_owned(),
            id: 0,
            after: wait,
        },
    }
}

/// Carries a failure of the core itself (session ownership, plugin approvals) through the gate's
/// transport unchanged. `CoreError::from_rpc` hands the same `CoreError` back: an ownership record that
/// cannot be written stays `internal`, a session another window holds stays `denied` / `sessionHeld`.
fn local_error(method: &str, error: crate::error::CoreError) -> RpcError {
    RpcError::Local {
        method: method.to_owned(),
        source: Box::new(error),
    }
}

/// Longest the clean-up of a just-created session may wait for its channel's close and for the delete.
const DISCARD_WAIT: Duration = Duration::from_secs(10);

impl Channels {
    pub(crate) fn new(
        supervisor: Arc<Supervisor>,
        wait: Duration,
        feeds: mpsc::UnboundedSender<Feed>,
        agent_tools: Option<Arc<crate::agent_tools::AgentTools>>,
        leases: Arc<crate::session_lease::Leases>,
        plugin_approvals: Arc<crate::plugin_approvals::PluginApprovals>,
        history_loading: Arc<crate::history_loading::HistoryLoading>,
    ) -> Self {
        Self {
            #[cfg(test)]
            test_transport: Mutex::new(None),
            supervisor,
            queue_returns: Arc::default(),
            store: OnceLock::new(),
            wait,
            inner: Mutex::new(Inner::default()),
            locks: Mutex::new(HashMap::new()),
            feeds,
            restoring: Mutex::new(HashMap::new()),
            foreign: AtomicU64::new(0),
            guest_callbacks: Mutex::new(HashMap::new()),
            child_controls: Mutex::new(HashMap::new()),
            agent_tools,
            leases,
            plugin_approvals,
            history_loading,
            switch_generation: AtomicU64::new(0),
            admit_core: admit::Link::default(),
        }
    }

    /// Installs the session store before any request is admitted.
    pub(crate) fn bind_store(&self, store: vw_session::SessionStore) {
        assert!(self.store.set(store).is_ok(), "session store already bound");
    }

    /// Enqueues an admitted boundary before any request can fail or be cancelled. The pump
    /// receiver is gone only during shutdown, when all continuations are ending too.
    pub(crate) fn deliver_boundary(&self, applied: vw_session::Applied) {
        if applied.boundary_generation.is_some() {
            let _ = self.feeds.send(Feed::Boundary(applied));
        }
    }

    /// Establishes the producer boundary before writing to its channel.
    fn admit_generation(&self, generation: u64, method: &str) -> Result<(), RpcError> {
        let Some(store) = self.store.get() else {
            return Ok(());
        };
        if let Some(applied) = store.advance_generation(generation) {
            self.deliver_boundary(applied);
            Ok(())
        } else {
            Err(RpcError::Timeout {
                method: method.to_owned(),
                id: 0,
                after: self.wait,
            })
        }
    }

    fn session_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        locked(&self.locks)
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    /// Drops the lock entry of a session nobody else is waiting on.
    fn forget_lock(&self, id: &str, lock: &Arc<tokio::sync::Mutex<()>>) {
        let mut locks = locked(&self.locks);
        // Two references: the map's and ours. Anyone else holding one is about to use it.
        if Arc::strong_count(lock) == 2 {
            locks.remove(id);
        }
    }

    #[cfg(test)]
    fn bind(&self, id: &str, conn: Connection, key: ChannelKey) {
        self.bind_applied(
            id,
            conn,
            key,
            self.switch_generation(),
            self.instruction_last(),
        );
    }

    /// Binds a channel whose open request was sent at Developer-switch generation `applied`, after the save
    /// numbers up to `last` (read before that request). The chat's instruction number is written in the same locked
    /// step as the slot, so a live channel always has one.
    fn bind_applied(&self, id: &str, conn: Connection, key: ChannelKey, applied: u64, last: u64) {
        let mut inner = locked(&self.inner);
        inner.instructions.open(id, key, last);
        if let Some(old) = inner.slots.get(id).filter(|old| old.alive()) {
            // Never expected (opens are serialized per session); keep the newer, report it.
            warn!(
                old = old.key.1,
                new = key.1,
                "a session got a second channel; keeping the newer"
            );
        }
        self.queue_returns.channel_replaced(id);
        inner.slots.insert(
            id.to_owned(),
            Slot {
                conn,
                key,
                last_used: Instant::now(),
                switch_applied: applied,
            },
        );
    }

    /// The id Vibe assigned when it imported this CLI history, else the caller's id.
    pub(crate) fn canonical(&self, id: &str) -> String {
        locked(&self.inner)
            .imported
            .get(id)
            .cloned()
            .unwrap_or_else(|| id.to_owned())
    }

    /// Test hook: Vibe imported conversation `from` as `to`.
    #[cfg(test)]
    pub(crate) fn imported_as(&self, from: &str, to: &str) {
        locked(&self.inner).imported.insert(from.into(), to.into());
    }

    /// Attached requests follow an imported conversation; stored-history operations keep their own id. A runtime
    /// read is answered only for the attached session, so it follows too (it does not reopen a session itself).
    pub(crate) fn canonical_params(&self, method: &str, params: &mut Value) {
        if method != "runtime/read" && crate::routing::needs_channel(method, params).is_none() {
            return;
        }
        if let Some(id) = params["sessionId"].as_str() {
            params["sessionId"] = Value::String(self.canonical(id));
        }
    }

    /// Moves a channel from `from` to `to` (the server handed the channel's session to a new id). A no-op when
    /// `from` has no channel (already moved: `handoff` calls it again for every hand-off).
    pub(crate) fn rebind(&self, from: &str, to: &str) -> Result<(), crate::error::CoreError> {
        if from == to {
            return Ok(());
        }
        let mut inner = locked(&self.inner);
        if !inner.slots.contains_key(from) {
            return Ok(());
        }
        let lease = self.leases.claim(to)?;
        if let Some(slot) = inner.slots.remove(from) {
            self.history_loading.stop(from);
            debug!(
                channel_id = slot.key.1,
                "channel now carries a new session id"
            );
            self.leases.retain(to, slot.key, lease);
            self.queue_returns.channel_replaced(from);
            self.queue_returns.channel_replaced(to);
            inner.slots.insert(to.to_owned(), slot);
            inner.instructions.inherit(from, to);
            self.leases.release(from);
        }
        Ok(())
    }

    /// The session's live channel, marked as used now. A binding whose channel is dead (its server
    /// died and the restart has not been handled yet) counts as no channel: a command then opens a
    /// new one on the new server instead of failing on the dead one.
    pub(crate) fn bound(&self, id: &str) -> Option<Connection> {
        self.bound_with_key(id).map(|(conn, _)| conn)
    }

    /// The live channel and its generation captured together, so a late replacement cannot be closed by a delete.
    pub(crate) fn bound_with_key(&self, id: &str) -> Option<(Connection, ChannelKey)> {
        let mut inner = locked(&self.inner);
        let slot = inner.slots.get_mut(id).filter(|slot| slot.alive())?;
        slot.last_used = Instant::now();
        Some((slot.conn.clone(), slot.key))
    }

    /// True when the session has a live channel and is not being restored (see `recovery.rs`: a
    /// command for a session being restored must wait for its profile, so it opens it itself).
    pub(crate) fn has_channel(&self, id: &str) -> bool {
        !self.is_restoring(id) && locked(&self.inner).slots.get(id).is_some_and(Slot::alive)
    }

    /// Starts one restore of `id` (counted: concurrent restores overlap).
    pub(crate) fn begin_restore(&self, id: &str) {
        *locked(&self.restoring).entry(id.to_owned()).or_insert(0) += 1;
    }

    /// Ends one restore of `id`.
    pub(crate) fn end_restore(&self, id: &str) {
        let mut restoring = locked(&self.restoring);
        if let Some(count) = restoring.get_mut(id) {
            *count -= 1;
            if *count == 0 {
                restoring.remove(id);
            }
        }
    }

    /// True while some flow is restoring `id`'s profile.
    pub(crate) fn is_restoring(&self, id: &str) -> bool {
        locked(&self.restoring).contains_key(id)
    }

    /// The session a channel carries.
    pub(crate) fn session_of(&self, key: ChannelKey) -> Option<String> {
        locked(&self.inner)
            .slots
            .iter()
            .find(|(_, slot)| slot.key == key)
            .map(|(id, _)| id.clone())
    }

    /// The live channel that carries `id`.
    pub(crate) fn key_of(&self, id: &str) -> Option<ChannelKey> {
        locked(&self.inner)
            .slots
            .get(id)
            .filter(|slot| slot.alive())
            .map(|slot| slot.key)
    }

    /// Marks the channel `key` as used (an event arrived on it).
    pub(crate) fn touch(&self, key: ChannelKey) {
        if let Some(slot) = locked(&self.inner)
            .slots
            .values_mut()
            .find(|slot| slot.key == key)
        {
            slot.last_used = Instant::now();
        }
    }

    /// A fresh subscription to channel `key` (after its old one lagged), for the pump.
    pub(crate) fn resubscribe(&self, key: ChannelKey) -> Option<Subscription> {
        locked(&self.inner)
            .slots
            .values()
            .find(|slot| slot.key == key && slot.conn.death().is_none())
            .map(|slot| slot.conn.subscribe())
    }

    /// The channel `key` ended: when it ended alone (including an acknowledged stop close), its
    /// binding is forgotten and the session it carried is returned. Core-initiated closes remove
    /// their binding first. When the whole process died, the binding stays for restart (`reset`).
    pub(crate) fn lost(&self, key: ChannelKey) -> Option<String> {
        let mut inner = locked(&self.inner);
        let (id, slot) = inner.slots.iter().find(|(_, slot)| slot.key == key)?;
        let alone = !slot.conn.process_died()
            && slot.conn.death().is_some_and(|report| {
                matches!(
                    report.cause,
                    DeathCause::ChannelClosed { .. }
                        | DeathCause::Wedged { .. }
                        | DeathCause::ClosedByClient
                )
            });
        if !alone {
            return None;
        }
        let id = id.clone();
        self.history_loading.stop(&id);
        inner.slots.remove(&id);
        self.leases.release(&id);
        Some(id)
    }

    /// A callback for `session_id` arrived on channel `channel_id`; when no channel holds that session (a
    /// subagent's card on its parent's channel) its answer must go back there (see `guest_callbacks`).
    /// Returns the session that channel carries (the subagent's parent) when the callback was recorded.
    pub(crate) fn note_callback(
        &self,
        session_id: &str,
        callback_id: &str,
        channel_id: u64,
    ) -> Option<String> {
        if self.key_of(session_id).is_some() {
            return None;
        }
        locked(&self.guest_callbacks).insert(callback_id.to_owned(), channel_id);
        locked(&self.inner)
            .slots
            .iter()
            .find(|(_, slot)| slot.key.1 == channel_id && slot.alive())
            .map(|(id, _)| id.clone())
    }

    /// The server closed `callback_id` (answered, cancelled, its turn ended).
    pub(crate) fn forget_callback(&self, callback_id: &str) {
        locked(&self.guest_callbacks).remove(callback_id);
    }

    /// The live channel a guest callback arrived on, marked as used now.
    fn guest_channel(&self, callback_id: &str) -> Option<(Connection, ChannelKey)> {
        let channel_id = *locked(&self.guest_callbacks).get(callback_id)?;
        let mut inner = locked(&self.inner);
        let slot = inner
            .slots
            .values_mut()
            .find(|slot| slot.key.1 == channel_id && slot.alive())?;
        slot.last_used = Instant::now();
        Some((slot.conn.clone(), slot.key))
    }

    /// A new server generation: every binding of an older one is dead. Returns the sessions that
    /// had a channel (to be read on the new server, without attaching).
    pub(crate) fn reset(&self, generation: u64) -> Vec<String> {
        // guest callbacks died with the old server (and channel ids start again).
        locked(&self.guest_callbacks).clear();
        let mut inner = locked(&self.inner);
        let gone: Vec<String> = inner
            .slots
            .iter()
            .filter(|(_, slot)| slot.key.0 < generation)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &gone {
            self.history_loading.stop(id);
            inner.slots.remove(id);
        }
        gone
    }

    /// Records the session `origin`'s main view shows (`None`: none).
    pub(crate) fn set_viewed(&self, origin: &'static str, id: Option<String>) {
        let mut inner = locked(&self.inner);
        match id {
            Some(id) => inner.viewed.insert(origin, id),
            None => inner.viewed.remove(origin),
        };
    }

    /// The sessions the windows show now (their holder is checked).
    pub(crate) fn viewed_ids(&self) -> Vec<String> {
        let inner = locked(&self.inner);
        let mut ids: Vec<String> = inner.viewed.values().cloned().collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// The open channels, for the status report.
    pub(crate) fn open_channels(&self) -> Vec<OpenChannel> {
        let mut open: Vec<OpenChannel> = locked(&self.inner)
            .slots
            .iter()
            .filter(|(_, slot)| slot.alive())
            .map(|(id, slot)| OpenChannel {
                session_id: id.clone(),
                channel_id: slot.key.1,
                idle: slot.last_used.elapsed(),
            })
            .collect();
        open.sort_by_key(|c| c.channel_id);
        open
    }

    /// Counts a dropped item for a session that another channel holds.
    pub(crate) fn note_foreign(&self) -> u64 {
        self.foreign.fetch_add(1, Ordering::Relaxed) + 1
    }
}

#[cfg(test)]
#[path = "channels_generation_tests.rs"]
mod generation_tests;
#[cfg(test)]
#[path = "channels_unit_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "channels_admit_tests.rs"]
mod admit_tests;
#[cfg(all(test, unix))]
#[path = "channels_continue_target_tests.rs"]
mod continue_target_tests;
#[cfg(all(test, unix))]
#[path = "channels_forms_tests.rs"]
mod forms_tests;
#[cfg(all(test, unix))]
#[path = "channels_recovery_hold_tests.rs"]
mod recovery_hold_tests;
#[cfg(all(test, unix))]
#[path = "channels_test_server.rs"]
pub(crate) mod test_server;
