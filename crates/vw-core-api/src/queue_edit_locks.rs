//! Tracks this core's queue edit locks so normal app shutdown releases them before Vibe stops.
//! Depends on the forwarded queue edit methods and the session-scoped gate transport.
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use crate::core::Shared;
use crate::error::{CoreError, ErrorCode};
use serde_json::{Value, json};
use tokio::sync::{RwLock, RwLockReadGuard};
use vw_platform::sync::LockRecover;

const PREFIX: &str = "session/turn/queue/edit/";
#[derive(Clone)]
struct TrackedEdit {
    session: String,
    item: String,
    edit: String,
    /// A timed-out start may still arrive later; only a reply proves this edit was held.
    confirmed: bool,
}
impl TrackedEdit {
    fn from_params(params: &Value) -> Option<Self> {
        Some(Self {
            session: params["sessionId"].as_str()?.to_owned(),
            item: params["queueItemId"].as_str()?.to_owned(),
            edit: params["editId"].as_str()?.to_owned(),
            confirmed: false,
        })
    }
    fn key(&self) -> (String, String) {
        (self.session.clone(), self.edit.clone())
    }
}

/// Read guards allow edits in different chats concurrently; shutdown takes the write guard.
#[derive(Default)]
pub(crate) struct Edits {
    barrier: RwLock<()>,
    closing: AtomicBool,
    active: Mutex<HashMap<(String, String), TrackedEdit>>,
}
impl Edits {
    pub(crate) async fn enter(
        &self,
        method: &str,
    ) -> Result<Option<RwLockReadGuard<'_, ()>>, CoreError> {
        if !method.starts_with(PREFIX) {
            return Ok(None);
        }
        let guard = self.barrier.read().await;
        if self.closing.load(Ordering::Acquire) {
            return Err(CoreError::new(
                ErrorCode::ServerUnavailable,
                vw_vocabulary::text("queueEditClosing").unwrap_or_default(),
            ));
        }
        Ok(Some(guard))
    }
    /// Return only a lock recorded by this core for this exact chat and item.
    pub(crate) fn edit_id(&self, session: &str, item: &str) -> Option<String> {
        let active = self.active.lock_or_recover();
        let mut matching = active
            .values()
            .filter(|edit| edit.session == session && edit.item == item);
        let edit = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        Some(edit.edit.clone())
    }
    /// Record before sending, so cancellation of the caller cannot leave an untracked successful start.
    pub(crate) fn before(&self, method: &str, params: &Value) -> bool {
        if method != "session/turn/queue/edit/start" {
            return false;
        }
        let Some(edit) = TrackedEdit::from_params(params) else {
            return false;
        };
        let mut active = self.active.lock_or_recover();
        let key = edit.key();
        if let std::collections::hash_map::Entry::Vacant(slot) = active.entry(key) {
            slot.insert(edit);
            true
        } else {
            false
        }
    }
    pub(crate) fn after(
        &self,
        method: &str,
        params: &Value,
        inserted: bool,
        result: &Result<vw_gate::Reply, CoreError>,
    ) {
        let Some(edit) = TrackedEdit::from_params(params) else {
            return;
        };
        let mut active = self.active.lock_or_recover();
        let Some(held) = active
            .get_mut(&edit.key())
            .filter(|held| held.item == edit.item)
        else {
            return;
        };
        let not_found = result.as_ref().is_err_and(|error| {
            error.code == ErrorCode::NotFound || error.server_code.as_deref() == Some("not_found")
        });
        let remove = match method {
            "session/turn/queue/edit/start" => {
                if result.is_ok() {
                    held.confirmed = true;
                }
                inserted
                    && result.as_ref().is_err_and(|error| {
                        !matches!(
                            error.code,
                            ErrorCode::Timeout | ErrorCode::ServerUnavailable | ErrorCode::Internal
                        )
                    })
            }
            "session/turn/queue/edit/save" | "session/turn/queue/edit/abandon" => {
                result.is_ok() || not_found
            }
            // A missing cancel is not proof that a timed-out start cannot arrive later.
            "session/turn/queue/edit/cancel" => result.is_ok() && held.confirmed,
            _ => false,
        };
        if remove {
            active.remove(&edit.key());
        }
    }
}

/// Bounded so the existing native shutdown deadline still applies if a session is unavailable.
pub(crate) async fn release_at_shutdown(shared: &Arc<Shared>) {
    shared.queue_edits.closing.store(true, Ordering::Release);
    let work = async {
        let _exclusive = shared.queue_edits.barrier.write().await;
        let active = std::mem::take(&mut *shared.queue_edits.active.lock_or_recover());
        for edit in active.into_values() {
            if !edit.confirmed {
                tracing::warn!(session_id = %edit.session, edit_id = %edit.edit,
                    "queue edit start was uncertain at shutdown; lock cleanup unresolved");
                continue;
            }
            let params =
                json!({"sessionId":&edit.session,"queueItemId":&edit.item,"editId":&edit.edit});
            // Cancel preserves the original and lets Vibe drain an unpaused queue.
            if let Err(error) = shared
                .gate
                .call("session/turn/queue/edit/cancel", params, None)
                .await
            {
                tracing::warn!(session_id = %edit.session, edit_id = %edit.edit, %error,
                    "queue edit cancel failed during shutdown");
            }
        }
    };
    if tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .is_err()
    {
        tracing::warn!("queue edit lock cleanup timed out during shutdown");
    }
}
