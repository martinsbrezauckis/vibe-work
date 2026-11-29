//! One controlled Vibe restart after a vault unlock, so the person's saved new-chat default is confirmed at once.
//!
//! A Vibe process that started with the vault locked has no usable model catalog: it reports the saved `active_model`
//! unpinned, and in the same process it only fetches the catalog again on its own retry schedule (measured with the
//! pinned 3.1.5: about 30 s after the failed fetch, longer after repeated failures); a `config/read` with a catalog
//! refresh or an attached `config/reload` does not fetch it. A new process fetches it at once. So after the person
//! unlocks, when the lobby still reports the saved default unpinned, Core closes command admission, checks busy,
//! then reads each live chat's loop inventory before asking for one restart. A busy chat, saved loop or unanswered
//! inventory defers the restart for a bounded quiet retry. The composer keeps its guard while the default is
//! unresolved, and the unlock result gives the person the same explanation.
//!
//! Depends on: the key service status, `default_model` (saved alias), the gate's lobby `config/read`, `recovery` and
//! `stop_tree` (busy checks), the supervisor's restart hold and state. Called by: `key_replace` after `UnlockVault`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tracing::{info, warn};
use vw_supervisor::SupervisorState;

use crate::core::Shared;

/// How long the unlock waits for the new server before answering anyway.
const RESTART_WAIT: Duration = Duration::from_secs(60);
const ADMISSION_WAIT: Duration = Duration::from_secs(5);
const LOOP_INVENTORY_WAIT: Duration = Duration::from_secs(2);
const RETRY_EVERY: Duration = Duration::from_secs(5);
const RETRY_FOR: Duration = Duration::from_secs(600);
const RETRY_ATTEMPTS: usize = 120;

/// The same unresolved-default sentence used by Settings, with a retry bound only when retrying.
const UNRESOLVED_NOTICE: &str = "Vibe Work could not confirm your saved default model yet. Choose a model in each new chat, or restart Vibe Work.";
const DEFERRED_NOTICE: &str = "Vibe Work could not confirm your saved default model yet. Choose a model in each new chat, or restart Vibe Work. Vibe Work will retry when chats are quiet for up to 10 minutes.";

enum Attempt {
    Done,
    Deferred,
    Requested,
    Unresolved,
}

/// Why a restart would cut something the person has going, if anything does.
fn busy(shared: &Shared) -> Option<(String, &'static str)> {
    shared.store.views().into_iter().find_map(|view| {
        let id = view.session_id;
        let reason = if crate::recovery::working(shared, &id) {
            "a turn, an approval card or a queued message is active"
        } else if crate::stop_tree::working(shared, &id) {
            "a stop is still in progress"
        } else if crate::recovery::never_ran(shared, &id) {
            "a new chat has not sent its first message yet"
        } else if view
            .state
            .pointer("/backgroundProcesses")
            .and_then(Value::as_array)
            .is_some_and(|all| all.iter().any(|p| p["status"] == "running"))
        {
            "a background process is running"
        } else {
            return None;
        };
        Some((id, reason))
    })
}

fn generation(shared: &Shared) -> Option<u64> {
    match &*shared.supervisor.state().borrow() {
        SupervisorState::Ready { generation, .. } => Some(*generation),
        _ => None,
    }
}

/// The check (module header), once per successful unlock. Never fails the unlock.
/// A deferred worker retries at most 120 times over 10 minutes, stopping after the first requested restart.
pub(crate) async fn after_unlock(shared: &Arc<Shared>) -> Option<&'static str> {
    crate::default_model::saved_alias(shared)?;
    let Ok(held) = shared.default_recovery_lock.clone().try_lock_owned() else {
        return Some(DEFERRED_NOTICE);
    };
    match attempt(shared).await {
        Attempt::Done | Attempt::Requested => None,
        Attempt::Unresolved => Some(UNRESOLVED_NOTICE),
        Attempt::Deferred => {
            let weak = Arc::downgrade(shared);
            tokio::spawn(async move {
                let _held = held;
                let deadline = tokio::time::Instant::now() + RETRY_FOR;
                for _ in 0..RETRY_ATTEMPTS {
                    if tokio::time::timeout_at(deadline, tokio::time::sleep(RETRY_EVERY))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    let Some(shared) = weak.upgrade() else {
                        return;
                    };
                    if matches!(
                        &*shared.supervisor.state().borrow(),
                        SupervisorState::Stopped { .. } | SupervisorState::Failed { .. }
                    ) {
                        return;
                    }
                    match tokio::time::timeout_at(deadline, attempt(&shared)).await {
                        Ok(Attempt::Deferred) => {}
                        Ok(Attempt::Done | Attempt::Requested | Attempt::Unresolved) => return,
                        Err(_) => break,
                    }
                }
                warn!(
                    "saved default recovery: automatic retry ended after 120 attempts or 10 minutes"
                );
            });
            Some(DEFERRED_NOTICE)
        }
    }
}

async fn loop_inventory(shared: &Shared) -> Result<(), &'static str> {
    // A live channel keeps Vibe's scheduler running. Its loop list must answer while admission is closed.
    tokio::time::timeout(LOOP_INVENTORY_WAIT, async {
        #[cfg(test)]
        if barrier::pause_inventory_once_taken(shared) {
            std::future::pending::<()>().await;
        }
        let mut reads = tokio::task::JoinSet::new();
        for open in shared.channels.open_channels() {
            let id = open.session_id;
            let channels = shared.channels.clone();
            reads.spawn(async move {
                let reply = channels
                    .request("loops/list", json!({"sessionId":id}))
                    .await
                    .map_err(|_| "a live chat's loops could not be read")?;
                let loops = reply
                    .get("loops")
                    .and_then(Value::as_array)
                    .ok_or("a live chat's loop inventory was malformed")?;
                if !loops.is_empty() {
                    return Err("a live chat has a saved loop");
                }
                Ok(())
            });
        }
        while let Some(read) = reads.join_next().await {
            read.map_err(|_| "a live chat's loop inventory task failed")??;
        }
        Ok(())
    })
    .await
    .map_err(|_| "a live chat's loop inventory did not answer")?
}

async fn wait_for_relaunch(shared: &Shared, before: Option<u64>) -> bool {
    let mut state = shared.supervisor.state();
    let ready = tokio::time::timeout(
        RESTART_WAIT,
        state.wait_for(|s| {
            matches!(s, SupervisorState::Ready { generation, .. } if Some(*generation) != before)
                || matches!(
                    s,
                    SupervisorState::Failed { .. } | SupervisorState::Stopped { .. }
                )
        }),
    )
    .await;
    match ready {
        Ok(Ok(observed)) => {
            matches!(&*observed, SupervisorState::Ready { generation, .. } if Some(*generation) != before)
        }
        _ => false,
    }
}

async fn attempt(shared: &Shared) -> Attempt {
    let Some(saved) = crate::default_model::saved_alias(shared) else {
        return Attempt::Done;
    };
    match shared.config.keys.as_deref() {
        Some(keys) => {
            let status = keys.status().await.map_err(|_| ());
            #[cfg(test)]
            let status = barrier::status_read(shared, barrier::StatusPhase::AfterUnlock, status);
            match status.map(|s| s.key) {
                Ok(vw_keys::KeyPresence::Ready { .. }) => {}
                Ok(vw_keys::KeyPresence::Missing) => return Attempt::Done,
                Ok(vw_keys::KeyPresence::Unknown) | Err(()) => return Attempt::Deferred,
            }
        }
        None => return Attempt::Deferred,
    }
    let lobby = match shared.gate.call("config/read", json!({}), None).await {
        Ok(reply) => reply.result,
        Err(error) => {
            warn!(%error, "saved default check after unlock: the lobby config could not be read");
            return Attempt::Deferred;
        }
    };
    if lobby["config"]["activeModelPinned"] == true {
        return Attempt::Done;
    }
    let mut hold = match tokio::time::timeout(ADMISSION_WAIT, shared.supervisor.hold_restart())
        .await
    {
        Ok(Some(hold)) => hold,
        Ok(None) => {
            info!(
                saved,
                "saved default model unconfirmed after unlock; Vibe is not ready, so it is not restarted"
            );
            return Attempt::Deferred;
        }
        Err(_) => {
            info!(
                saved,
                "saved default model unconfirmed after unlock; Vibe command admission did not drain, so it is not restarted"
            );
            return Attempt::Deferred;
        }
    };
    if let Some((session_id, reason)) = busy(shared) {
        info!(
            saved,
            session_id,
            reason,
            "saved default model still unconfirmed after unlock; Vibe is not restarted while a chat is busy; \
             new chats ask for a model choice until Vibe confirms it or Vibe Work restarts"
        );
        return Attempt::Deferred;
    }
    #[cfg(test)]
    barrier::after_idle_check(shared).await;
    if let Err(reason) = loop_inventory(shared).await {
        info!(
            saved,
            reason,
            "saved default model still unconfirmed; restart deferred until the chat is quiet"
        );
        return Attempt::Deferred;
    }
    if let Some((session_id, reason)) = busy(shared) {
        info!(
            saved,
            session_id,
            reason,
            "saved default model still unconfirmed; restart deferred while a chat is busy"
        );
        return Attempt::Deferred;
    }
    let before = generation(shared);
    if !hold.restart() {
        info!(
            saved,
            "saved default model unconfirmed after unlock; Vibe is not ready, so it is not restarted"
        );
        return Attempt::Deferred;
    }
    info!(
        saved,
        "saved default model unconfirmed after unlock; restarting Vibe once so it reads the model catalog"
    );
    if !wait_for_relaunch(shared, before).await {
        warn!("Vibe did not come back within the unlock's wait after the requested restart");
        return Attempt::Unresolved;
    }
    Attempt::Requested
}

#[cfg(test)]
pub(crate) mod barrier {
    use std::collections::{HashMap, HashSet};
    use std::sync::{Mutex, OnceLock};
    use tokio::sync::oneshot;
    use vw_platform::sync::LockRecover;

    use super::Shared;

    pub(crate) struct Hook {
        pub entered: oneshot::Sender<()>,
        pub resume: oneshot::Receiver<()>,
    }

    static HOOKS: OnceLock<Mutex<HashMap<usize, Hook>>> = OnceLock::new();
    static PAUSED_INVENTORIES: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();
    type StatusFaults = HashMap<usize, (Option<StatusFault>, Option<StatusFault>)>;
    static STATUS_FAULTS: OnceLock<Mutex<StatusFaults>> = OnceLock::new();

    #[derive(Clone, Copy)]
    pub(crate) enum StatusFault {
        Error,
        Unknown,
    }

    #[derive(Clone, Copy)]
    pub(crate) enum StatusPhase {
        BeforeUnlock,
        AfterUnlock,
    }

    pub(crate) fn install_status_fault(
        shared: &Shared,
        before: Option<StatusFault>,
        after: Option<StatusFault>,
    ) {
        STATUS_FAULTS
            .get_or_init(Mutex::default)
            .lock_or_recover()
            .insert(std::ptr::from_ref(shared) as usize, (before, after));
    }

    pub(crate) fn clear_status_fault(shared: &Shared) {
        STATUS_FAULTS
            .get_or_init(Mutex::default)
            .lock_or_recover()
            .remove(&(std::ptr::from_ref(shared) as usize));
    }

    pub(crate) fn status_read(
        shared: &Shared,
        phase: StatusPhase,
        status: Result<vw_keys::KeyStatus, ()>,
    ) -> Result<vw_keys::KeyStatus, ()> {
        let key = std::ptr::from_ref(shared) as usize;
        let fault = STATUS_FAULTS
            .get_or_init(Mutex::default)
            .lock_or_recover()
            .get_mut(&key)
            .and_then(|faults| match phase {
                StatusPhase::BeforeUnlock => faults.0.take(),
                StatusPhase::AfterUnlock => faults.1.take(),
            });
        match fault {
            Some(StatusFault::Error) => Err(()),
            Some(StatusFault::Unknown) => status.map(|mut status| {
                status.key = vw_keys::KeyPresence::Unknown;
                if matches!(phase, StatusPhase::BeforeUnlock) {
                    status.vault = vw_vault::VaultStatus::NoVault;
                }
                status
            }),
            None => status,
        }
    }

    fn hooks() -> &'static Mutex<HashMap<usize, Hook>> {
        HOOKS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(crate) fn install(shared: &Shared, hook: Hook) {
        hooks()
            .lock_or_recover()
            .insert(std::ptr::from_ref(shared) as usize, hook);
    }

    pub(crate) fn pause_inventory_once(shared: &Shared) {
        PAUSED_INVENTORIES
            .get_or_init(Mutex::default)
            .lock_or_recover()
            .insert(std::ptr::from_ref(shared) as usize);
    }

    pub(super) fn pause_inventory_once_taken(shared: &Shared) -> bool {
        PAUSED_INVENTORIES
            .get_or_init(Mutex::default)
            .lock_or_recover()
            .remove(&(std::ptr::from_ref(shared) as usize))
    }

    pub(super) async fn after_idle_check(shared: &Shared) {
        let hook = hooks()
            .lock_or_recover()
            .remove(&(std::ptr::from_ref(shared) as usize));
        if let Some(hook) = hook {
            let _ = hook.entered.send(());
            let _ = hook.resume.await;
        }
    }
}
