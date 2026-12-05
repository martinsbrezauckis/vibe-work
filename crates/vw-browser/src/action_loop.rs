//! The browser action loop: provider checks, Stop cancellation, execution and receipts.
//! Depends on the driver and native authorization callbacks; called by core agent tools and browser commands.
//! Authorization begins inside the Stop scope; only host-built tokens reach the synchronous page act.

use serde_json::Value;
use std::sync::{Arc, atomic::Ordering};

use crate::act::Action;
use crate::driver::{
    ActError, Browser, CANCELED_UNCONFIRMED, Navigate, STOPPED, STOPPED_UNCONFIRMED, refused,
};
use crate::sessions::{Actor, Outcome};

impl Browser {
    /// `browser_act`: one action by `by`, answered with a receipt. The action log records it either way.
    ///
    /// # Errors
    /// The refusal or failure text (`ActError`).
    pub async fn act(
        &self,
        session_id: &str,
        action: Action,
        by: Actor,
        nav: &dyn Navigate,
    ) -> Result<Value, ActError> {
        self.act_inner(session_id, action, by, nav, None).await
    }

    /// Runs an agent act with its authenticated receipt's rule checker; also retained by any queued retry.
    ///
    /// # Errors
    /// The refusal or failure text (`ActError`).
    pub async fn act_with_rule_check(
        &self,
        session_id: &str,
        action: Action,
        by: Actor,
        nav: &dyn Navigate,
        check: crate::delegation::PendingRuleCheck,
    ) -> Result<Value, ActError> {
        self.act_inner(session_id, action, by, nav, Some(check))
            .await
    }

    async fn act_inner(
        &self,
        session_id: &str,
        action: Action,
        by: Actor,
        nav: &dyn Navigate,
        admitted_check: Option<crate::delegation::PendingRuleCheck>,
    ) -> Result<Value, ActError> {
        // Subscribe before checking Stop: a Stop followed by resume is still cancellation of this act.
        let mut cancel = self.sessions.cancel_signal(session_id);
        self.check_stopped_before_act(session_id, &action, by)?;
        let action = self.bind_point(session_id, action)?;
        let unknown_key = self.check_unknown_input(session_id, &action, by)?;
        let target = self.target_text(session_id, &action);
        if !matches!(action, Action::Dialog(_))
            && let Some(receipt) = self.dialog_receipt(session_id)
        {
            return Ok(receipt);
        }
        if let Err(error) = self.check_ref(session_id, &action) {
            self.log(session_id, by, &action, &target, &Err(error.clone()));
            return Err(error);
        }
        let state = self.sessions.state(session_id);
        if state.pending_native_click.is_some() {
            return Err(refused(crate::native_focus::CLICK_WAITING));
        }
        let _flight = self
            .sessions
            .begin_unless_stopped(session_id, by)
            .ok_or_else(|| {
                let error = refused(STOPPED);
                self.log(session_id, by, &action, &target, &Err(error.clone()));
                error
            })?;
        let mut rule_check = None;
        let mut authorization_token = None;
        let native_sent = Arc::new(crate::act_effect::ActState::default());
        let result = {
            let work = Box::pin(async {
                // Rule capture can wait; keep it inside the cancellable action, before consent or dispatch.
                if by == Actor::Agent {
                    if let Some(check) = admitted_check {
                        rule_check = Some(check);
                        crate::native_focus::rule_allows(rule_check.as_ref()).await?;
                    } else {
                        rule_check = self.capture_rule_check(session_id).await?;
                        // A rule that could not be found is a failing check: refuse before consent or any effect.
                        crate::native_focus::rule_allows(rule_check.as_ref()).await?;
                    }
                }
                let consent = if by == Actor::User {
                    None
                } else {
                    self.consent_before_action(session_id, &action, by).await?
                };
                authorization_token.clone_from(&consent);
                self.perform(
                    session_id,
                    &action,
                    nav,
                    consent.as_ref(),
                    by,
                    native_sent.clone(),
                )
                .await
            });
            // An observed Stop wins before any new effectful work, including when capture becomes ready too.
            tokio::select! {
                biased;
                _ = cancel.changed(), if by == Actor::Agent => Err(ActError { capture_block: None, protected_values_withheld: None, outcome: Outcome::Stopped,
                    text: canceled_text(self.sessions.stopped(session_id), &native_sent) }),
                result = work => result,
                receipt = self.wait_for_dialog(session_id), if !matches!(action, Action::Dialog(_)) => Ok(receipt),
            }
        };
        let result = without_untargeted_key_retry(&action, result);
        if by == Actor::Agent
            && !native_sent.load(Ordering::Acquire)
            && result
                .as_ref()
                .is_err_and(|error| error.text == crate::native_focus::FOCUS_REQUEST)
        {
            return self
                .queue_focus_retry(
                    session_id,
                    (action, authorization_token),
                    target,
                    cancel,
                    unknown_key,
                    rule_check,
                )
                .await;
        }
        if self.sessions.stopped(session_id) {
            self.service.dismiss_dialog(session_id).await;
        }
        let result = self.finish_unknown_input(
            session_id,
            unknown_key,
            result,
            native_sent.load(Ordering::Acquire),
        );
        let result = self.record_action(session_id, &action, by, result).await;
        self.log(session_id, by, &action, &target, &result);
        result
    }

    /// Stop takes precedence over later guards, including an unresolved earlier input.
    fn check_stopped_before_act(
        &self,
        session_id: &str,
        action: &Action,
        by: Actor,
    ) -> Result<(), ActError> {
        if by == Actor::Agent && self.sessions.stopped(session_id) {
            let target = self.target_text(session_id, action);
            let error = refused(STOPPED);
            self.log(session_id, by, action, &target, &Err(error.clone()));
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn finish_native_action(
        mut result: Result<Value, ActError>,
        sent: bool,
    ) -> Result<Value, ActError> {
        if sent {
            match &mut result {
                Ok(_) => {}
                Err(error) => {
                    if error.outcome == Outcome::Refused {
                        error.outcome = Outcome::Failed;
                    }
                    // The fixed sentence comes first: the MCP layer passes a failure through unchanged only when it
                    // starts with it, so the act's own reason (which can quote the page) never decides that label.
                    // A reason written as a refusal ("Not run: ...") is not true any more once input was sent.
                    let reason = error.text.trim();
                    let reason = reason.strip_prefix("Not run: ").unwrap_or(reason);
                    error.text = if reason.is_empty() {
                        format!("{POST_INPUT_FAILED} {POST_INPUT_ADVICE}")
                    } else {
                        let boundary = if reason.ends_with(['.', '!', '?', '…']) {
                            ""
                        } else {
                            "."
                        };
                        format!("{POST_INPUT_FAILED} {reason}{boundary} {POST_INPUT_ADVICE}")
                    };
                }
            }
        }
        result
    }
}

// A key without an observed target must not later act on a different focused field.
fn without_untargeted_key_retry(
    action: &Action,
    result: Result<Value, ActError>,
) -> Result<Value, ActError> {
    match result {
        Err(error)
            if error.text == crate::native_focus::FOCUS_REQUEST
                && matches!(
                    action,
                    Action::Press {
                        reference: None,
                        ..
                    }
                ) =>
        {
            Err(refused(crate::point::NOT_IN_FRONT))
        }
        result => result,
    }
}

/// First sentence of every act that failed or stopped after native input was sent. `vw-agent-tools`' MCP layer
/// matches it as an exact prefix to keep such a failure from being reported as "Not run:".
pub const POST_INPUT_FAILED: &str = "Stopped or failed after native input was sent.";

/// Why a repeat is risky after input was sent, and what to do instead.
const POST_INPUT_ADVICE: &str = "The page may have acted on it, so repeating the act could do it twice. Do not repeat the act; check the Browser tab.";

/// The text of an agent act that a Stop (`stopped`) or an ended turn cancelled while it ran. An act that may already
/// have had an effect says its outcome is unknown, never "Not run". Native input has its own sentence
/// (`finish_native_action` puts [`POST_INPUT_FAILED`] in front), so this keeps the plain text for it and the result
/// is never weaker than "may have run", also when the act did both.
fn canceled_text(stopped: bool, state: &crate::act_effect::ActState) -> String {
    match (
        stopped,
        state.had_effect() && !state.load(Ordering::Acquire),
    ) {
        (true, false) => STOPPED.to_owned(),
        (true, true) => STOPPED_UNCONFIRMED.to_owned(),
        (false, false) => {
            "Not run: this browser act was canceled because its turn ended or was replaced."
                .to_owned()
        }
        (false, true) => CANCELED_UNCONFIRMED.to_owned(),
    }
}

#[cfg(test)]
mod canceled_tests {
    use super::*;
    use crate::act_effect::ActState;

    #[test]
    fn navigating_enter_receipt_separates_the_reason_and_uncertainty() {
        let reason = "the page moved; read the page again";
        let error = refused(format!("Not run: {reason}"));
        let error = Browser::finish_native_action(Err(error), true).unwrap_err();
        assert_eq!(error.outcome, Outcome::Failed);
        assert_eq!(
            error.text,
            format!("{POST_INPUT_FAILED} {reason}. {POST_INPUT_ADVICE}")
        );
    }

    #[test]
    fn receipt_preserves_completed_sentences_and_refusals_before_input() {
        let reason = "The field changed before confirmation.";
        let error = Browser::finish_native_action(Err(refused(reason)), true).unwrap_err();
        assert_eq!(
            error.text,
            format!("{POST_INPUT_FAILED} {reason} {POST_INPUT_ADVICE}")
        );
        let error = Browser::finish_native_action(Err(refused(" ")), true).unwrap_err();
        assert_eq!(
            error.text,
            format!("{POST_INPUT_FAILED} {POST_INPUT_ADVICE}")
        );
        let reason = "Not run: the capture folder is outside this chat's folder.";
        let error = Browser::finish_native_action(Err(refused(reason)), false).unwrap_err();
        assert_eq!(
            (error.outcome, error.text.as_str()),
            (Outcome::Refused, reason)
        );
    }

    /// Every combination of Stop or ended turn, an effect and native input: what the agent reads after
    /// `finish_native_action` says "Not run" only when nothing could have happened.
    #[test]
    fn a_cancelled_act_never_says_not_run_once_it_may_have_run() {
        for stopped in [true, false] {
            for effect in [false, true] {
                for native in [false, true] {
                    let state = ActState::default();
                    if effect {
                        let click =
                            crate::parse(&serde_json::json!({"action":"click","ref":"e12345678"}))
                                .expect("a valid act");
                        state.may_have_effect(&click);
                    }
                    state.store(native, Ordering::Release);
                    let text = canceled_text(stopped, &state);
                    let error = ActError {
                        capture_block: None,
                        protected_values_withheld: None,
                        outcome: Outcome::Stopped,
                        text,
                    };
                    let shown = Browser::finish_native_action(Err(error), native)
                        .unwrap_err()
                        .text;
                    let may_have_run = effect || native;
                    assert_eq!(
                        shown.starts_with("Outcome unknown:")
                            || shown.starts_with(POST_INPUT_FAILED),
                        may_have_run,
                        "stopped {stopped}, effect {effect}, native {native}: {shown}"
                    );
                    assert_eq!(shown.starts_with("Not run:"), !may_have_run, "{shown}");
                }
            }
        }
    }
}
