//! Orders a controlled restart with commands already admitted to the server.
//! Depends on the supervisor's published connection and state. Called by the core dispatcher and unlock recovery.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use tokio::sync::{OwnedRwLockWriteGuard, RwLockReadGuard};
use vw_platform::sync::LockRecover;
use vw_rpc::{Connection, Multiplexer};

use super::{Inner, Supervisor, SupervisorState};

/// Exclusive admission hold for one ready server. Dropping it without requesting a restart restores the same
/// connection and generation; a requested restart keeps admission closed until the next server is ready or fails.
pub struct RestartHold {
    inner: Arc<Inner>,
    generation: u64,
    conn: Connection,
    mux: (Multiplexer, u64, bool),
    guard: Option<OwnedRwLockWriteGuard<()>>,
    requested: bool,
}

impl Supervisor {
    /// Requests a fresh bounded restart after automatic retries gave up. Returns whether this call
    /// requested it. Concurrent actions share one start; reads, ready servers and shutdown never retry.
    #[must_use]
    pub fn retry_failed(&self) -> bool {
        if *self.shutdown.borrow() {
            return false;
        }
        let requested = self.inner.state.send_if_modified(|state| {
            if !matches!(state, SupervisorState::Failed { .. }) {
                return false;
            }
            *state = SupervisorState::Starting;
            true
        });
        if requested {
            self.inner.retry_failed.notify_one();
        }
        requested
    }

    /// Marks a command admitted until its result and core store effects have been recorded.
    pub async fn admission(&self) -> RwLockReadGuard<'_, ()> {
        self.inner.admission.read().await
    }

    /// Blocks external command admission while the core finishes starting a server.
    pub async fn hold_admission(&self) -> OwnedRwLockWriteGuard<()> {
        self.inner.admission.clone().write_owned().await
    }

    /// Closes admission synchronously after earlier commands drain. Returns `None` if no live ready server remains.
    pub async fn hold_restart(&self) -> Option<RestartHold> {
        let guard = self.hold_admission().await;
        let generation = match &*self.inner.state.borrow() {
            SupervisorState::Ready { generation, .. } => *generation,
            _ => return None,
        };
        if *self.shutdown.borrow() || self.monitor.lock_or_recover().is_none() {
            return None;
        }
        let (conn, conn_generation) = self.inner.conn.borrow().clone()?;
        let mux = self.inner.mux.borrow().clone()?;
        if conn_generation != generation || mux.1 != generation || conn.death().is_some() {
            return None;
        }
        self.inner.conn.send_replace(None);
        self.inner.mux.send_replace(None);
        Some(RestartHold {
            inner: self.inner.clone(),
            generation,
            conn,
            mux,
            guard: Some(guard),
            requested: false,
        })
    }
}

impl RestartHold {
    /// Requests exactly one restart of the held generation. A concurrent death makes this a no-op.
    pub fn restart(&mut self) -> bool {
        if self.requested
            || self.conn.death().is_some()
            || !matches!(
                &*self.inner.state.borrow(),
                SupervisorState::Ready { generation, .. } if *generation == self.generation
            )
        {
            return false;
        }
        self.requested = true;
        self.inner
            .restart_generation
            .store(self.generation, Ordering::SeqCst);
        self.inner.restart.notify_one();
        true
    }
}

impl Drop for RestartHold {
    fn drop(&mut self) {
        if !self.requested {
            if self.conn.death().is_none()
                && matches!(
                    &*self.inner.state.borrow(),
                    SupervisorState::Ready { generation, .. } if *generation == self.generation
                )
                && self.inner.conn.borrow().is_none()
                && self.inner.mux.borrow().is_none()
            {
                self.inner
                    .conn
                    .send_replace(Some((self.conn.clone(), self.generation)));
                self.inner.mux.send_replace(Some(self.mux.clone()));
            }
            return;
        }
        let Some(guard) = self.guard.take() else {
            return;
        };
        let mut state = self.inner.state.subscribe();
        let before = self.generation;
        let done = move |s: &SupervisorState| {
            matches!(s, SupervisorState::Ready { generation, .. } if *generation != before)
                || matches!(
                    s,
                    SupervisorState::Failed { .. } | SupervisorState::Stopped { .. }
                )
        };
        if done(&state.borrow()) {
            return;
        }
        // An unlock future may be cancelled while the monitor is stopping the old server. Keep cached channels
        // excluded until the monitor publishes its replacement even when that caller goes away.
        tokio::spawn(async move {
            let _guard = guard;
            let _ = state.wait_for(done).await;
        });
    }
}

#[cfg(test)]
mod connection_tests {
    use std::time::Duration;

    use super::*;
    use crate::SupervisorConfig;

    #[tokio::test]
    async fn lobby_wait_skips_a_published_connection_to_the_dead_process() {
        let config = SupervisorConfig::new("unused".into(), "unused".into(), "unused".into());
        let supervisor =
            Supervisor::pending(config, Arc::new(crate::NoSecret), SupervisorState::Starting);
        let config = vw_rpc::ConnectionConfig {
            interrupt_before_close: true,
            ..Default::default()
        };
        let (output, _old_peer) = tokio::io::duplex(64);
        let old_process =
            vw_rpc::MultiplexerBuilder::new(config.clone()).start(output, tokio::io::sink());
        let old_lobby = old_process.open_channel().unwrap();
        let owner = old_process.open_channel().unwrap();
        supervisor
            .inner
            .conn
            .send_replace(Some((old_lobby.clone(), 1)));
        owner.abort_close();
        assert!(old_lobby.process_died());
        assert!(old_lobby.death().is_none());

        let (output, _new_peer) = tokio::io::duplex(64);
        let new_process = vw_rpc::MultiplexerBuilder::new(config).start(output, tokio::io::sink());
        let new_lobby = new_process.open_channel().unwrap();
        let inner = supervisor.inner.clone();
        let replacement = tokio::spawn(async move {
            inner.conn.send_replace(Some((new_lobby, 2)));
        });
        let (lobby, generation) = supervisor
            .connection_tagged(Duration::from_secs(2))
            .await
            .unwrap();
        replacement.await.unwrap();
        assert_eq!(generation, 2);
        assert!(!lobby.process_died());
    }
}
