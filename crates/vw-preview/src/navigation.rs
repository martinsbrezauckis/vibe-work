//! Navigation lifecycle and cancellation for service operations.
//! Depends on hooks, registry and the engine continuation contract; called by hooks and service operations.
//! The browser engine handles DNS; no address-policy continuation reopens a URL.

use std::sync::Arc;
use std::sync::{Mutex, PoisonError};

use crate::hooks::{Hooks, Inner};
use crate::service::PreviewService;
use crate::state::Entry;

/// Distinct even for two attempts at the same URL. Mount labels also change on every remount.
#[derive(Clone, Debug)]
pub(crate) struct Navigation {
    pub(crate) load_addresses: crate::load_addresses::LoadAddresses,
    pub(crate) generation: u64,
    /// Current-generation media sends subscribe before dispatch; invalidation cancels their transfer.
    pub(crate) capture_dispatch: Arc<DispatchGate>,
}

/// Serializes each short network-future poll with page invalidation. No lock is held while I/O waits.
#[derive(Debug)]
pub(crate) struct DispatchGate {
    revoked: Mutex<bool>,
    cancelled: tokio::sync::watch::Sender<bool>,
}

impl Default for DispatchGate {
    fn default() -> Self {
        Self {
            revoked: Mutex::new(false),
            cancelled: tokio::sync::watch::channel(false).0,
        }
    }
}

impl DispatchGate {
    pub(crate) fn revoke(&self) {
        *self.revoked.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.cancelled.send_replace(true);
    }

    pub(crate) fn revoked(&self) -> bool {
        *self.revoked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) async fn run<F: std::future::Future>(&self, future: F) -> Result<F::Output, ()> {
        let mut cancelled = self.cancelled.subscribe();
        let mut future = std::pin::pin!(future);
        tokio::select! {
            biased;
            () = async {
                while !*cancelled.borrow() && cancelled.changed().await.is_ok() {}
            } => Err(()),
            answer = std::future::poll_fn(|cx| {
                let revoked = self.revoked.lock().unwrap_or_else(PoisonError::into_inner);
                if *revoked {
                    std::task::Poll::Ready(Err(()))
                } else {
                    future.as_mut().poll(cx).map(Ok)
                }
            }) => answer,
        }
    }
}

impl Default for Navigation {
    fn default() -> Self {
        Self {
            load_addresses: crate::load_addresses::LoadAddresses::default(),
            generation: 0,
            capture_dispatch: Arc::new(DispatchGate::default()),
        }
    }
}

impl Entry {
    pub(crate) fn cancel_navigation(&mut self) {
        if let Some(mount) = &mut self.mount {
            mount.navigation.capture_dispatch.revoke();
            mount.navigation.capture_dispatch = Arc::new(DispatchGate::default());
            mount.navigation.generation = mount.navigation.generation.wrapping_add(1);
        }
    }
}

struct AgentNavigation {
    inner: Arc<Inner>,
    session: String,
}

impl Drop for AgentNavigation {
    fn drop(&mut self) {
        if let Some(entry) = self.inner.lock().entries.get_mut(&self.session) {
            entry.agent_navigation = entry.agent_navigation.saturating_sub(1);
        }
    }
}

impl PreviewService {
    /// Admission of a newer command cancels DNS before waiting for the previous command's load lock.
    pub(crate) fn cancel_pending_navigation(&self, session: &str) {
        let mut state = self.inner.lock();
        if let Some(entry) = state.entries.get_mut(session) {
            entry.cancel_navigation();
        }
        drop(state);
        self.inner.changed(session);
    }

    /// Gives the agent's existing bounded retry ownership of pending redirects until this guard drops.
    #[must_use]
    pub fn agent_navigation(&self, session: &str) -> impl Drop + Send + use<> {
        let mut state = self.inner.lock();
        let entry = state.entry(session);
        entry.cancel_navigation();
        entry.agent_navigation += 1;
        AgentNavigation {
            inner: self.inner.clone(),
            session: session.to_owned(),
        }
    }
}

impl Hooks {
    pub(crate) fn begin_navigation(&self, label: &str) -> Option<u64> {
        let mut state = self.0.lock();
        let session = state.session_of(label)?.to_owned();
        let entry = state.entry(&session);
        entry.cancel_navigation();
        (entry.agent_navigation == 0)
            .then(|| entry.mount.as_ref().map(|m| m.navigation.generation))
            .flatten()
    }
}
