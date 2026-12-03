//! One-use focus waits for authorized native input. Depends on the browser, original authorization and Stop signal.
//! Called by the action loop only after an OS focus refusal with no press sent; never activates a window itself.

use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::act::Action;
use crate::delegation::PendingRuleCheck;
use crate::driver::{ActError, Browser, NavFuture, Navigate, refused};
use crate::sessions::unknown_input::Key;
use crate::sessions::{Actor, Outcome, Sessions};

pub(crate) const FOCUS_REQUEST: &str = "No input has been sent: Vibe Work needs to be in front. Ask the user to bring it forward; this action will try once.";
pub(crate) const CLICK_WAITING: &str = "A native action is already waiting for Vibe Work to come to the front. Do not repeat it; ask the user to bring the window forward or press Pause or Stop to cancel.";
const FOCUS_WAIT: Duration = Duration::from_secs(60);

struct Pending {
    sessions: Arc<Sessions>,
    session: String,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.sessions.clear_native_click(&self.session);
    }
}

struct StayInPage;
impl Navigate for StayInPage {
    fn open<'a>(&'a self, _: &'a str, _: &'a str) -> NavFuture<'a> {
        Box::pin(async { Err("A pending native action cannot navigate".to_owned()) })
    }
}

/// The refusal when the rule check itself could not run (its worker thread ended abnormally).
use crate::delegation::RULE_CHECK_FAILED;

/// Runs the current-rule check off the async worker: it locks the rule table and reads the rule files.
pub(crate) async fn rule_allows(check: Option<&PendingRuleCheck>) -> Result<(), ActError> {
    let Some(check) = check.cloned() else {
        return Ok(());
    };
    match tokio::task::spawn_blocking(move || check()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(refused(reason)),
        Err(_) => Err(refused(RULE_CHECK_FAILED)),
    }
}

impl Browser {
    /// Captures the person's current rule for this agent act, the rule it is about to be authorized under. The act
    /// takes it before its first attempt, so a rule that changes (for example from none to Ask) while that attempt
    /// runs is still seen by the queued retry's check. Capturing locks the rule table and reads the rule files: off
    /// the async worker, like each check.
    ///
    /// # Errors
    /// The refusal when the capture's worker thread ended abnormally (nothing has been done yet).
    pub(crate) async fn capture_rule_check(
        &self,
        session: &str,
    ) -> Result<Option<PendingRuleCheck>, ActError> {
        let (browser, session) = (self.clone(), session.to_owned());
        tokio::task::spawn_blocking(move || browser.pending_rule_check(&session))
            .await
            .map_err(|_| refused(RULE_CHECK_FAILED))
    }

    pub(crate) async fn queue_focus_retry(
        &self,
        session: &str,
        input: (Action, Option<Value>),
        target: String,
        cancel: tokio::sync::watch::Receiver<u64>,
        unknown_key: Option<Key>,
        rule_check: Option<PendingRuleCheck>,
    ) -> Result<Value, ActError> {
        let (action, token) = input;
        rule_allows(rule_check.as_ref()).await?;
        if !self.sessions.queue_native_click(session) {
            return Err(refused(CLICK_WAITING));
        }
        let pending = Pending {
            sessions: self.sessions.clone(),
            session: session.to_owned(),
        };
        // Keep this admitted document alive even if the model finishes its turn after the pending answer.
        let keep_mount = self.service.browser_save_guard(session).await;
        // Keep the original act's cancellation generation across mount protection's await.
        if self.sessions.stopped(session) || !matches!(cancel.has_changed(), Ok(false)) {
            return Err(refused(
                "The pending native action was canceled before it could wait for focus.",
            ));
        }
        self.sessions.end(
            session,
            Actor::Agent,
            action.name(),
            &target,
            Outcome::Refused,
            FOCUS_REQUEST,
        );
        let browser = self.clone();
        let session = session.to_owned();
        let work = async move {
            let _pending = pending;
            let _keep_mount = keep_mount;
            browser
                .retry_when_focused(
                    &session,
                    (&action, token.as_ref()),
                    &target,
                    cancel,
                    unknown_key,
                    rule_check,
                )
                .await
        };
        tokio::spawn(work);
        Ok(
            json!({"Outcome": FOCUS_REQUEST, "ok": false, "pending": true,
            "expiresInSeconds": FOCUS_WAIT.as_secs(),
            "note": "No input has been sent. This authorized act will try once when the window is key. Do not repeat it: it is already queued, and a repeat is refused while it waits. Ask the user to press Pause or Stop if they want to cancel. Its result will appear in Browser actions."}),
        )
    }

    async fn retry_when_focused(
        &self,
        session: &str,
        input: (&Action, Option<&Value>),
        target: &str,
        mut cancel: tokio::sync::watch::Receiver<u64>,
        unknown_key: Option<Key>,
        rule_check: Option<PendingRuleCheck>,
    ) -> Result<Value, ActError> {
        let (action, token) = input;
        let sent = Arc::new(crate::act_effect::ActState::default());
        let work = async {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                rule_allows(rule_check.as_ref()).await?;
                let result = self
                    .perform(
                        session,
                        action,
                        &StayInPage,
                        token,
                        Actor::Agent,
                        sent.clone(),
                    )
                    .await;
                if !sent.load(Ordering::Acquire)
                    && result
                        .as_ref()
                        .is_err_and(|error| error.text == FOCUS_REQUEST)
                {
                    continue;
                }
                return result;
            }
        };
        let result = tokio::select! {
            biased;
            _ = cancel.changed() => Err(ActError { capture_block: None, protected_values_withheld: None, outcome: Outcome::Stopped,
                text: "The pending native action was canceled before completion.".to_owned() }),
            result = tokio::time::timeout(FOCUS_WAIT, work) => result.unwrap_or_else(|_| Err(refused(
                "Not run: the window did not come to the front within 60 seconds; the pending action was canceled."
            ))),
        };
        // Session deletion cancels this wait; do not recreate its state or durable receipts.
        if self.sessions.state(session).pending_native_click.is_none() {
            return Err(refused(
                "The pending native action was canceled before completion.",
            ));
        }
        let result =
            self.finish_unknown_input(session, unknown_key, result, sent.load(Ordering::Acquire));
        self.log(session, Actor::Agent, action, target, &result);
        result
    }
}
