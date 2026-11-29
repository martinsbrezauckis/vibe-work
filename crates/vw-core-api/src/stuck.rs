//! Stuck sessions: sessions whose reopen after a server restart failed or did not finish in time.
//!
//! Users must never get stuck mid-work, and the core makes no automatic retries.
//! So after the first failed reopen the session is marked stuck; its commands are refused at once
//! (`sessionStuck`, nothing waits); its history stays readable through the lobby; and the user has two
//! explicit actions: try again (one bounded attempt, cancellable) or continue in a new chat (same
//! folder, same profile, linked).
//!
//! Depends on: `core` (`Core`, `Shared`), `recovery` (`open_session`), `restore` (profile of the new
//! session), `access`, `dispatch` (`session_call`), `event`, `view`. Called by: `recovery::reopen` (marks),
//! `dispatch` (refusals, the three commands), `core::status`.
//! Invariants:
//! - A stuck session is never opened implicitly: only `retryReopen` sends a resume for it, exactly one per
//!   call, bounded by `CoreConfig::retry_reopen_timeout`.
//! - Cancelling drops the attempt: the request future, its channel (closed on the server when dropped) and
//!   the per-session locks go with it.
//! - Other sessions never wait for a stuck one (no lock is shared).
//! - A retry's completion clears only its own cancellation switch; a replacement keeps its owner.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::Poll;
use vw_platform::sync::LockRecover;

use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use tracing::{info, warn};

use crate::access::FALLBACK_PROFILE;
use crate::command::{CommandResult, Origin};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::event::CoreEvent;
use crate::view::StuckView;

#[cfg(test)]
#[path = "stuck_tail_test_seam.rs"]
pub(crate) mod tail_test_seam;

/// The text users see for a stuck session.
pub(crate) const STUCK_TEXT: &str = "Vibe can't reopen this chat right now";

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock_or_recover()
}

/// The stuck sessions and the running retries.
#[derive(Default)]
pub(crate) struct StuckSessions {
    /// Stuck session -> the session `continueInNewSession` started for it.
    stuck: Mutex<BTreeMap<String, Option<String>>>,
    /// Running `retryReopen` attempts, each with its cancel switch.
    retries: Mutex<HashMap<String, Retry>>,
}

/// The sender and the unique owner whose completion may remove it.
struct Retry {
    owner: Arc<()>,
    cancel: oneshot::Sender<()>,
    completed: bool,
    outcome: watch::Receiver<Option<RetryOutcome>>,
}

pub(crate) type RetryOutcome = Result<CommandResult, CoreError>;

enum BeginRetry {
    Running(
        Arc<()>,
        oneshot::Receiver<()>,
        watch::Sender<Option<RetryOutcome>>,
    ),
    Completed(watch::Receiver<Option<RetryOutcome>>),
}

pub(crate) enum RetryRegistration<'a> {
    Running(RetryGuard<'a>, RetryCancel),
    Completed(watch::Receiver<Option<RetryOutcome>>),
}

/// Removes only this command's cancellation switch, including when its task is aborted.
pub(crate) struct RetryGuard<'a> {
    stuck: &'a StuckSessions,
    id: String,
    owner: Arc<()>,
    outcome: watch::Sender<Option<RetryOutcome>>,
}

/// The cancellation switch and identity of the retry it belongs to.
pub(crate) struct RetryCancel {
    pub(crate) receiver: oneshot::Receiver<()>,
    owner: Arc<()>,
}

impl Drop for RetryGuard<'_> {
    fn drop(&mut self) {
        self.stuck.end_retry(&self.id, &self.owner);
    }
}

impl RetryGuard<'_> {
    pub(crate) fn publish(&self, result: &RetryOutcome) {
        self.outcome.send_replace(Some(result.clone()));
    }
}

impl StuckSessions {
    /// Registers one cancellation switch across the server waits and reopen attempt.
    pub(crate) fn register_retry(&self, id: &str) -> RetryRegistration<'_> {
        match self.begin_retry(id) {
            BeginRetry::Running(owner, receiver, outcome) => RetryRegistration::Running(
                RetryGuard {
                    stuck: self,
                    id: id.to_owned(),
                    owner: owner.clone(),
                    outcome,
                },
                RetryCancel { receiver, owner },
            ),
            BeginRetry::Completed(outcome) => RetryRegistration::Completed(outcome),
        }
    }

    /// A completed resume marks only its own switch settled before success cleanup.
    pub(crate) fn settle_retry(&self, id: &str, owner: &Arc<()>) {
        self.complete_retry(id, owner);
    }

    /// Marks `id` stuck. Returns false when it already was.
    pub(crate) fn mark(&self, id: &str) -> bool {
        let mut stuck = locked(&self.stuck);
        if stuck.contains_key(id) {
            return false;
        }
        stuck.insert(id.to_owned(), None);
        true
    }

    /// True while `id` is stuck.
    pub(crate) fn is_stuck(&self, id: &str) -> bool {
        locked(&self.stuck).contains_key(id)
    }

    /// Unmarks `id`. Returns false when it was not stuck.
    fn clear(&self, id: &str) -> bool {
        locked(&self.stuck).remove(id).is_some()
    }

    fn set_continued(&self, id: &str, new_id: &str) {
        if let Some(slot) = locked(&self.stuck).get_mut(id) {
            *slot = Some(new_id.to_owned());
        }
    }

    fn continued_in(&self, id: &str) -> Option<String> {
        locked(&self.stuck).get(id).cloned().flatten()
    }

    /// The stuck sessions for the status report.
    pub(crate) fn list(&self) -> Vec<StuckView> {
        locked(&self.stuck)
            .iter()
            .map(|(id, link)| StuckView {
                session_id: id.clone(),
                continued_in: link.clone(),
            })
            .collect()
    }

    /// Registers a retry of `id`; a retry already running is cancelled (only one at a time).
    fn begin_retry(&self, id: &str) -> BeginRetry {
        let mut retries = locked(&self.retries);
        if let Some(retry) = retries.get(id)
            && retry.completed
        {
            return BeginRetry::Completed(retry.outcome.clone());
        }
        let (tx, rx) = oneshot::channel();
        let (outcome_tx, outcome_rx) = watch::channel(None);
        let owner = Arc::new(());
        let retry = Retry {
            owner: owner.clone(),
            cancel: tx,
            completed: false,
            outcome: outcome_rx,
        };
        if let Some(old) = retries.insert(id.to_owned(), retry) {
            let _ = old.cancel.send(());
        }
        BeginRetry::Running(owner, rx, outcome_tx)
    }

    #[cfg(test)]
    fn begin_retry_test(&self, id: &str) -> (Arc<()>, oneshot::Receiver<()>) {
        let BeginRetry::Running(owner, cancel, _) = self.begin_retry(id) else {
            panic!("test retry must start")
        };
        (owner, cancel)
    }

    fn end_retry(&self, id: &str, owner: &Arc<()>) {
        let mut retries = locked(&self.retries);
        if retries
            .get(id)
            .is_some_and(|retry| Arc::ptr_eq(&retry.owner, owner))
        {
            retries.remove(id);
        }
    }

    /// A completed effect stays visible until its command returns, so a concurrent retry coalesces.
    fn complete_retry(&self, id: &str, owner: &Arc<()>) {
        let mut retries = locked(&self.retries);
        if let Some(retry) = retries.get_mut(id)
            && Arc::ptr_eq(&retry.owner, owner)
        {
            retry.completed = true;
        }
    }

    /// Cancels the running retry of `id`. Returns false when none runs.
    fn cancel(&self, id: &str) -> bool {
        let mut retries = locked(&self.retries);
        if retries.get(id).is_some_and(|retry| retry.completed) {
            return false;
        }
        retries
            .remove(id)
            .is_some_and(|retry| retry.cancel.send(()).is_ok())
    }
}

/// The refusal for a command of a stuck session.
pub(crate) fn refusal(_id: &str, method: &str) -> CoreError {
    CoreError::new(
        ErrorCode::SessionStuck,
        format!("{STUCK_TEXT}. Try again or continue in a new chat."),
    )
    .with_method(method)
}

pub(crate) fn cancelled_retry() -> CoreError {
    CoreError::new(
        ErrorCode::Cancelled,
        "stopped waiting for Vibe to reopen the chat",
    )
    .with_method("session/resume")
}

pub(crate) async fn coalesced_result(
    mut outcome: watch::Receiver<Option<RetryOutcome>>,
) -> RetryOutcome {
    loop {
        if let Some(result) = outcome.borrow_and_update().clone() {
            return result;
        }
        if outcome.changed().await.is_err() {
            return Err(CoreError::new(
                ErrorCode::ServerUnavailable,
                "Vibe resumed the chat, but recovery did not finish",
            )
            .with_method("session/resume"));
        }
    }
}

async fn attempt_or_cancel<T>(
    attempt: impl Future<Output = T>,
    cancel: &mut oneshot::Receiver<()>,
) -> Option<T> {
    let mut attempt = std::pin::pin!(attempt);
    let mut entering = true;
    std::future::poll_fn(|cx| {
        // On entry, a Stop already acknowledged must win before open_session is first polled.
        if entering {
            entering = false;
            if std::pin::Pin::new(&mut *cancel).poll(cx).is_ready() {
                return Poll::Ready(None);
            }
        }
        // Once begun, an already-completed reopen keeps its success reply and cleanup.
        if let Poll::Ready(done) = attempt.as_mut().poll(cx) {
            return Poll::Ready(Some(done));
        }
        if std::pin::Pin::new(&mut *cancel).poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

impl Core {
    /// Runs an implicit open of `id` (a resume before a call, or a client's resume) bounded by
    /// `CoreConfig::reopen_timeout`. When it times out, or Vibe answers it with an error other than
    /// `not_found`, the session is marked stuck and the call fails with
    /// `sessionStuck`: nobody waits longer, and the user gets the two explicit actions (live: after a
    /// quit too, a session that was waiting on a bash approval may never answer a resume again).
    pub(crate) async fn bounded_open(
        &self,
        id: &str,
        open: impl std::future::Future<Output = Result<(), CoreError>>,
    ) -> Result<(), CoreError> {
        let bound = self.shared.config.reopen_timeout;
        let outcome = match tokio::time::timeout(bound, open).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => error,
            Err(_) => CoreError::new(
                ErrorCode::Timeout,
                format!("no answer to the reopen within {}s", bound.as_secs()),
            ),
        };
        // Not `serverUnavailable`: a restart in progress is no reason to give up on a session.
        if self.shared.interrupted_send.pending(id).is_some() {
            self.shared.channels.close(id).await;
        }
        let stuck = matches!(outcome.code, ErrorCode::Timeout | ErrorCode::ServerError)
            && !matches!(
                outcome.server_code.as_deref(),
                Some("not_found" | "invalid_params")
            );
        if !stuck {
            return Err(outcome);
        }
        self.note_stuck(id);
        Err(refusal(id, "session/resume"))
    }

    /// Marks a session stuck after a failed reopen and tells subscribers.
    pub(crate) fn note_stuck(&self, id: &str) {
        if self.shared.stuck.mark(id) {
            warn!(session_id = id, "chat is stuck: Vibe could not reopen it");
            self.emit_stuck(id, true);
        }
    }

    fn emit_stuck(&self, id: &str, stuck: bool) {
        self.shared.emit(CoreEvent::SessionStuck {
            session_id: id.to_owned(),
            stuck,
            continued_in: self.shared.stuck.continued_in(id),
        });
    }

    /// `retryReopen`: one bounded attempt to reopen a stuck (or channel-less) session.
    pub(crate) async fn retry_reopen(
        &self,
        origin: Origin,
        id: &str,
    ) -> Result<CommandResult, CoreError> {
        match self.shared.stuck.register_retry(id) {
            RetryRegistration::Running(guard, mut cancel) => {
                let result = self.retry_reopen_with_cancel(origin, id, &mut cancel).await;
                guard.publish(&result);
                result
            }
            RetryRegistration::Completed(outcome) => coalesced_result(outcome).await,
        }
    }

    pub(crate) async fn retry_reopen_with_cancel(
        &self,
        origin: Origin,
        id: &str,
        cancel: &mut RetryCancel,
    ) -> Result<CommandResult, CoreError> {
        // A Stop that completed during pre-dispatch admission wins before the attempt is polled.
        if cancel.receiver.try_recv().is_ok() {
            return Err(cancelled_retry());
        }
        let bound = self.shared.config.retry_reopen_timeout;
        let owner = cancel.owner.clone();
        let attempt = tokio::time::timeout(
            bound,
            self.open_session_for_retry(origin, id, bound, &owner),
        );
        let outcome = attempt_or_cancel(attempt, &mut cancel.receiver).await;
        if !matches!(outcome, Some(Ok(Ok(()))))
            && self.shared.interrupted_send.pending(id).is_some()
        {
            self.shared.channels.close(id).await;
        }
        match outcome {
            Some(Ok(Ok(()))) => {
                if self.shared.stuck.clear(id) {
                    info!(session_id = id, "a stuck session was reopened");
                    self.emit_stuck(id, false);
                }
                #[cfg(test)]
                tail_test_seam::pause_completed(std::ptr::from_ref(self) as usize, id).await;
                Ok(reopened_reply())
            }
            Some(Ok(Err(error))) => Err(error),
            Some(Err(_)) => Err(CoreError::new(
                ErrorCode::SessionStuck,
                format!("{STUCK_TEXT}: no answer within {}s", bound.as_secs()),
            )
            .with_method("session/resume")),
            None => Err(cancelled_retry()),
        }
    }

    /// `cancelReopen`.
    pub(crate) fn cancel_reopen(&self, id: &str) -> CommandResult {
        reply(json!({"cancelled": self.shared.stuck.cancel(id)}))
    }

    /// `continueInNewSession`: `session/start` in the stuck session's folder with its profile (the
    /// remembered one, else Vibe's record, else `ask`; a profile the core may not select itself becomes
    /// `ask`), then the link.
    pub(crate) async fn continue_in_new(
        &self,
        origin: Origin,
        id: &str,
    ) -> Result<CommandResult, CoreError> {
        let state = match self.shared.store.view(id) {
            Some(view) => view.state,
            None => self
                .shared
                .gate
                .call("session/read", json!({"sessionId": id}), None)
                .await
                .map_err(|e| CoreError::from_gate("session/read", &e))?
                .result
                .get("state")
                .cloned()
                .unwrap_or(Value::Null),
        };
        let mut agent = self
            .shared
            .access
            .remembered(id)
            .or_else(|| {
                state
                    .pointer("/session/approvalPolicy/name")
                    .or_else(|| state.pointer("/session/agent/name"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| FALLBACK_PROFILE.to_owned());
        let mut config = json!({"approvalPolicy": agent, "agent": "default"});
        if let Some(cwd) = state.pointer("/session/cwd").and_then(Value::as_str) {
            config["cwd"] = json!(cwd);
        }
        let params = json!({"agentConfig": config});
        if self
            .shared
            .gate
            .check("session/start", &params, None)
            .is_err()
        {
            FALLBACK_PROFILE.clone_into(&mut agent);
            config["approvalPolicy"] = json!(agent);
        }
        // The continued session stays in the stuck session's project.
        let hint = crate::projects_filing::inherit_hint(&self.shared, id);
        let result = Box::pin(crate::projects_filing::with_hint(
            hint,
            self.session_call(origin, "session/start", json!({"agentConfig": config})),
        ))
        .await?;
        if let CommandResult::Session { snapshot, .. } = &result {
            self.shared.stuck.set_continued(id, &snapshot.session_id);
            info!(
                session_id = id,
                new = snapshot.session_id,
                agent,
                "continued a stuck chat in a new one"
            );
            if self.shared.stuck.is_stuck(id) {
                self.emit_stuck(id, true);
            }
        }
        Ok(result)
    }
}

fn reply(result: Value) -> CommandResult {
    CommandResult::Reply {
        result,
        client_user_message_id: None,
        user_entry_ids: Vec::new(),
    }
}

pub(crate) fn reopened_reply() -> CommandResult {
    reply(json!({"reopened": true}))
}

#[cfg(test)]
mod tests {
    use super::{StuckSessions, attempt_or_cancel};
    use std::future::Future;
    use tokio::sync::oneshot::error::TryRecvError;

    #[test]
    fn overlapping_retry_cleanup_keeps_the_newest_cancellable() {
        let stuck = StuckSessions::default();
        let (first_owner, mut first) = stuck.begin_retry_test("session");
        let (second_owner, mut second) = stuck.begin_retry_test("session");
        assert_eq!(
            first.try_recv(),
            Ok(()),
            "replacement cancels the older attempt"
        );
        stuck.end_retry("session", &first_owner);
        assert_eq!(
            second.try_recv(),
            Err(TryRecvError::Empty),
            "older cleanup must keep the replacement active"
        );
        assert!(
            stuck.cancel("session"),
            "the replacement remains separately cancellable"
        );
        assert_eq!(second.try_recv(), Ok(()));
        stuck.end_retry("session", &second_owner);
    }

    #[test]
    fn delayed_cleanup_after_cancel_keeps_a_later_retry_and_other_sessions() {
        let stuck = StuckSessions::default();
        let (old_owner, mut old) = stuck.begin_retry_test("session");
        assert!(stuck.cancel("session"));
        assert_eq!(old.try_recv(), Ok(()));
        let (new_owner, mut new) = stuck.begin_retry_test("session");
        let (other_owner, mut other) = stuck.begin_retry_test("other");
        stuck.end_retry("session", &old_owner);
        assert_eq!(new.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(other.try_recv(), Err(TryRecvError::Empty));
        stuck.end_retry("session", &new_owner);
        assert!(
            !stuck.cancel("session"),
            "own completion removed its sender"
        );
        assert!(stuck.cancel("other"));
        assert_eq!(other.try_recv(), Ok(()));
        stuck.end_retry("other", &other_owner);
    }

    #[tokio::test]
    async fn cancellation_between_precheck_and_first_poll_skips_resume_attempt() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (sender, mut cancel) = tokio::sync::oneshot::channel();
        assert_eq!(cancel.try_recv(), Err(TryRecvError::Empty));
        sender.send(()).expect("the retry still owns its receiver");
        let sends = AtomicUsize::new(0);
        let attempt = async {
            sends.fetch_add(1, Ordering::SeqCst);
        };
        let outcome = attempt_or_cancel(attempt, &mut cancel).await;
        assert!(
            outcome.is_none(),
            "Stop must win before the attempt's first poll"
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn completed_attempt_wins_when_cancel_is_ready_on_a_later_poll() {
        let (done, ready) = tokio::sync::oneshot::channel::<usize>();
        let (sender, mut cancel) = tokio::sync::oneshot::channel();
        let race = attempt_or_cancel(async { ready.await.expect("attempt result") }, &mut cancel);
        let mut race = std::pin::pin!(race);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(race.as_mut().poll(&mut cx).is_pending());
        done.send(7).expect("attempt still listens");
        sender.send(()).expect("cancel still listens");
        assert!(matches!(
            race.as_mut().poll(&mut cx),
            std::task::Poll::Ready(Some(7))
        ));
    }
}
