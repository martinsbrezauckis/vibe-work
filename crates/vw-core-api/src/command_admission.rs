//! Bounded wait for commands that need the current Vibe server.
//! The dispatcher and internal turn continuations use it before their send and store effects.
use std::time::Duration;

use tokio::sync::RwLockReadGuard;

use crate::core::Shared;
use crate::error::{CoreError, ErrorCode};

/// A relaunch can need several handshakes; a command waits at most this long behind a restart hold.
pub(crate) const WAIT: Duration = Duration::from_secs(60);

pub(crate) async fn read(shared: &Shared) -> Result<RwLockReadGuard<'_, ()>, CoreError> {
    tokio::time::timeout(WAIT, shared.supervisor.admission())
        .await
        .map_err(|_| {
            CoreError::new(
                ErrorCode::ServerUnavailable,
                "Vibe Work is still restarting. Try again. Nothing was sent.",
            )
        })
}
