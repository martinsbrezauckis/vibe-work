//! Native guard prompts stay with their connected caller until answered.
//! Uses the shared confirmer; every invocation keeps its own one-use decision.
use crate::core::Shared;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::{sync::watch, task::AbortHandle, time::Duration};
use vw_gate::{Confirmation, ConfirmationRequest};
use vw_platform::sync::LockRecover;
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
struct Pending {
    id: String,
    session_id: Option<String>,
    result: watch::Receiver<Option<Confirmation>>,
    task: AbortHandle,
    waiters: usize,
}
pub(crate) struct Calls {
    pending: Mutex<HashMap<String, Pending>>,
    changed: watch::Sender<u64>,
}
impl Default for Calls {
    fn default() -> Self {
        Self {
            pending: Mutex::default(),
            changed: watch::channel(0).0,
        }
    }
}
impl Calls {
    /// Waits for this chat's native guard decisions to leave the app, while another chat's guards can stay open.
    pub(crate) async fn wait_session_drained(&self, sessions: &[&str], limit: Duration) -> bool {
        let mut changed = self.changed.subscribe();
        tokio::time::timeout(limit, async {
            loop {
                if !self.pending.lock_or_recover().values().any(|call| {
                    call.session_id
                        .as_deref()
                        .is_some_and(|id| sessions.contains(&id))
                }) {
                    return true;
                }
                if changed.changed().await.is_err() {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false)
    }
}
impl Drop for Calls {
    fn drop(&mut self) {
        for pending in self
            .pending
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            pending.task.abort();
        }
    }
}
struct Owner<'a> {
    calls: &'a Calls,
    key: String,
    id: String,
    cancel: bool,
}
impl Drop for Owner<'_> {
    fn drop(&mut self) {
        if !self.cancel {
            return;
        }
        let mut calls = self.calls.pending.lock_or_recover();
        if let Some(call) = calls.get_mut(&self.key).filter(|call| call.id == self.id) {
            call.waiters = call.waiters.saturating_sub(1);
            if call.waiters == 0 {
                call.task.abort();
                calls.remove(&self.key);
                self.calls.changed.send_modify(|version| *version += 1);
            }
        }
    }
}
fn pending(
    shared: &Arc<Shared>,
    mut request: ConfirmationRequest,
) -> Result<(String, String, watch::Receiver<Option<Confirmation>>), String> {
    let mut key = format!("{}:{}", request.method, request.params);
    let (id, result) = {
        let mut calls = shared.guard_asks.pending.lock_or_recover();
        // Concurrent calls must never reuse one native Allow, even when their text is identical.
        if calls.contains_key(&key) {
            key = format!(
                "{key}:concurrent:{}",
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
        }
        if let Some(pending) = calls.get_mut(&key) {
            pending.waiters += 1;
            (pending.id.clone(), pending.result.clone())
        } else {
            if calls.len() >= 500 {
                return Err(vw_vocabulary::texts::AGENT_PROMPT_LIMIT.into());
            }
            let id = format!(
                "guard-{}",
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            request.params["askId"] = serde_json::Value::String(id.clone());
            let session_id = request.params["sessionId"].as_str().map(str::to_owned);
            let presentation = shared.confirmer.begin(request);
            let (send, result) = watch::channel(None);
            // A No is handed to the waiting caller, which returns the declined result; the turn goes on.
            let task = tokio::spawn(async move {
                let answer = presentation.await;
                send.send_replace(Some(answer));
            });
            calls.insert(
                key.clone(),
                Pending {
                    id: id.clone(),
                    session_id,
                    result: result.clone(),
                    task: task.abort_handle(),
                    waiters: 1,
                },
            );
            (id, result)
        }
    };
    Ok((key, id, result))
}

/// Keeps the native prompt open until the caller receives its answer or disconnects.
pub(crate) async fn wait(
    shared: &Arc<Shared>,
    request: ConfirmationRequest,
    what: &str,
) -> Result<(), String> {
    decision(shared, request, what, false).await.map(|_| ())
}

/// Browser callers retain the structured No for their action logs and receipts.
pub(crate) async fn answer(
    shared: &Arc<Shared>,
    request: ConfirmationRequest,
    what: &str,
) -> Result<(Confirmation, u64), String> {
    decision(shared, request, what, true).await
}

async fn decision(
    shared: &Arc<Shared>,
    request: ConfirmationRequest,
    what: &str,
    include_refusal: bool,
) -> Result<(Confirmation, u64), String> {
    let (key, id, mut result) = pending(shared, request)?;
    let mut owner = Owner {
        calls: &shared.guard_asks,
        key,
        id: id.clone(),
        cancel: true,
    };
    result
        .wait_for(Option::is_some)
        .await
        .map_err(|_| "Permission prompt closed.".to_owned())?;
    let answer = (*result.borrow()).unwrap_or(Confirmation::Declined);
    {
        let mut calls = shared.guard_asks.pending.lock_or_recover();
        // The first waiter to wake closes this sheet's entry; a newer sheet for the same exact command keeps its own.
        if calls.get(&owner.key).is_some_and(|p| p.id == id) {
            calls.remove(&owner.key);
            shared
                .guard_asks
                .changed
                .send_modify(|version| *version += 1);
        }
    }
    owner.cancel = false;
    // Only this invocation receives the native decision.
    if answer.approved() || include_refusal {
        let record = shared.asks.outcome(&id);
        Ok((
            answer,
            record.map_or(shared.asks.now_ms(), |r| r.ask.opened_at),
        ))
    } else {
        Err(shared.asks.outcome(&id).map_or_else(
            || answer.agent_text(what),
            |r| vw_ask::agent_text(&r.outcome, what),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Held;
    impl vw_gate::Confirmer for Held {
        async fn confirm(&self, _: &ConfirmationRequest) -> Confirmation {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn guard_drain_waits_only_for_the_stopped_chat() {
        let fixture = crate::feature_test_core::Fixture::with_confirmer(Held).await;
        let request = |session| ConfirmationRequest {
            method: "vibe-work/gitGuard".into(),
            requester: vw_gate::Requester::Agent,
            summary: "held Git command".into(),
            params: serde_json::json!({"sessionId":session,"command":"git branch -m a b"}),
            always: None,
        };
        let (key, id, _) = pending(&fixture.core.shared, request("stopped")).unwrap();
        let (other_key, other_id, _) = pending(&fixture.core.shared, request("other")).unwrap();
        let shared = fixture.core.shared.clone();
        let waiter = tokio::spawn(async move {
            shared
                .guard_asks
                .wait_session_drained(&["stopped"], Duration::from_secs(1))
                .await
        });
        tokio::task::yield_now().await;
        assert!(
            !waiter.is_finished(),
            "the stopped chat still has a held guard"
        );
        drop(Owner {
            calls: &fixture.core.shared.guard_asks,
            key,
            id,
            cancel: true,
        });
        assert!(waiter.await.unwrap(), "the stopped chat's guard drained");
        assert!(
            !fixture
                .core
                .shared
                .guard_asks
                .wait_session_drained(&["other"], Duration::from_millis(20))
                .await,
            "the other chat's guard must remain held"
        );
        drop(Owner {
            calls: &fixture.core.shared.guard_asks,
            key: other_key,
            id: other_id,
            cancel: true,
        });
        fixture.finish().await;
    }

    /// A native guard may remain registered after its local ask is cancelled. Stop must use its
    /// bounded recovery if that guard does not drain, without claiming the chat is free.
    #[tokio::test(start_paused = true)]
    async fn unconfirmed_stop_refuses_when_a_guard_cannot_drain() {
        let fixture = crate::feature_test_core::Fixture::with_confirmer(Held).await;
        let shared = &fixture.core.shared;
        let state = json!({"session":{"id":"chat","harness":"unified","createdAt":1,
            "bumpedAt":1,"status":{"type":"running","activeTurnId":"turn"}},"eventId":0,
            "turns":[{"id":"turn","status":"in_progress"}],"history":[]});
        let _ = shared.store.load(state, vw_session::LoadKind::New).unwrap();
        let (client, _server) = tokio::io::duplex(16_384);
        let (read, write) = tokio::io::split(client);
        let connection =
            vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
        shared.channels.bind_test_peer("chat", connection, (0, 1));
        let (key, id, _) = pending(
            shared,
            ConfirmationRequest {
                method: "vibe-work/gitGuard".into(),
                requester: vw_gate::Requester::Agent,
                summary: "held Git command".into(),
                params: json!({"sessionId":"chat","command":"git branch -m a b"}),
                always: None,
            },
        )
        .unwrap();
        let _ask = shared.asks.open_own(
            "approval",
            Some("chat".into()),
            vw_ask::Requester::Agent,
            vec![vw_ask::Choice::Once, vw_ask::Choice::No],
            None,
        );
        let stopping = crate::stops::requested(
            shared,
            &crate::Command::StopSession {
                session_id: "chat".into(),
            },
        );
        assert!(crate::stops::had_held_ask_at_stop(shared, "chat"));
        let result =
            crate::stop_tree::stop_with(&fixture.core, "chat", std::future::ready(Ok(()))).await;
        crate::stops::finished(shared, &stopping, result.is_ok());
        let error = result.expect_err("the native guard never drained");
        assert_eq!(error.code, crate::ErrorCode::ServerUnavailable);
        assert_eq!(
            error.message,
            "Vibe Work could not confirm that this chat's work has ended. Check the chat when it reconnects."
        );
        drop(Owner {
            calls: &shared.guard_asks,
            key,
            id,
            cancel: true,
        });
        fixture.finish().await;
    }

    #[tokio::test]
    async fn simultaneous_git_calls_have_separate_decisions() {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let request = |call| ConfirmationRequest {
            method: "vibe-work/gitGuard".into(),
            requester: vw_gate::Requester::Agent,
            summary: "git reset --hard HEAD~1".into(),
            params: serde_json::json!({"sessionId":"s", "cwd":"/project",
                "command":"git reset --hard HEAD~1", "toolCallId":call}),
            always: None,
        };
        let first = pending(&fixture.core.shared, request("first")).unwrap();
        let second = pending(&fixture.core.shared, request("second")).unwrap();
        // Abort before polling the server-free fixture's native presenter.
        for call in fixture
            .core
            .shared
            .guard_asks
            .pending
            .lock()
            .unwrap()
            .values()
        {
            call.task.abort();
        }
        assert_ne!(first.1, second.1, "one Allow must cover only one tool call");
        fixture.finish().await;
    }
}
