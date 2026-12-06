//! Person Stop from trusted helper session state. Uses the existing app interrupt and warning notice routes.
//! Work binds each stop to its owning turn; a delayed observer or interrupt cannot stop a later turn.
//! Invariant: the chat notice says "by you" only when the helper gives no connection-loss reason for the stop;
//! the helper's own fence for an unconfirmed open is no stop of the agent's work and is not reported.
use super::agent_browser::Browser;
use crate::{Command, Core, Origin, core::Shared};
use serde_json::{Value, json};
use std::sync::Arc;
use vw_agent_tools::wire;
use vw_platform::sync::LockRecover;
use vw_vocabulary::texts::AGENT_FIREFOX_CONTROL_LOST;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stopped {
    pub chat: String,
    pub browser: Browser,
    pub turn: Option<String>,
    pub cause: Cause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    Person,
    ConnectionEnded,
    FirefoxControlLost,
}

impl Cause {
    fn connection_ended(self) -> bool {
        self != Self::Person
    }
}

pub(super) const FIREFOX_CONTROL_LOST: &str = "FIREFOX_CONTROL_LOST_WINDOW_CLOSED";

/// Recognizes the helper's typed connection-ended reasons. An absent or unknown reason keeps the person attribution.
pub(super) fn cause(row: &Value, profile: &str) -> Cause {
    match row["suspensionReason"].as_str() {
        Some(FIREFOX_CONTROL_LOST) if profile == "firefox:agent" && row["state"] == "stopped" => {
            Cause::FirefoxControlLost
        }
        _ if connection_ended(row) => Cause::ConnectionEnded,
        _ => Cause::Person,
    }
}

/// Generic connection reasons also used when reconciling disconnected profile bindings.
pub(super) fn connection_ended(row: &Value) -> bool {
    matches!(
        row["suspensionReason"].as_str(),
        Some("ADAPTER_DISCONNECTED" | "WINDOW_CLOSED" | "SESSION_CHANGED" | "LEASE_EXPIRED")
    )
}

/// The helper ends a session with this reason when the agent's own close removed the chat's last tab and the browser
/// confirmed it (`tabs.final_close.v2`). Nobody pressed Stop and nothing is wrong: the session just ended.
pub(super) fn last_tab_closed(row: &Value) -> bool {
    row["state"] == "stopped" && row["suspensionReason"] == "LAST_TAB_CLOSED"
}

/// The helper's own fence for an open the browser never confirmed (`START_UNCONFIRMED`). The agent's open call
/// already returned its failure; nobody pressed Stop and the agent's turn continues, so it is not reported.
pub(super) fn helper_fence(row: &Value) -> bool {
    row["suspensionReason"] == "START_UNCONFIRMED"
}

/// The chat's warning line for a stop the app did not ask for.
pub(super) fn notice(stop: &Stopped) -> String {
    match stop.cause {
        Cause::FirefoxControlLost => "Stopped in Firefox: the connection to the agent's Firefox was lost, so its window closed, including any tab you opened in it. Your chat is kept. Ask Vibe to open Firefox again to continue.".into(),
        Cause::ConnectionEnded => format!(
            "Stopped in {}: the browser connection ended",
            stop.browser.name()
        ),
        Cause::Person => format!("Stopped in {} by you", stop.browser.name()),
    }
}

/// Ends every reason for a call whose action was already sent.
const MAY_HAVE_RUN: &str = "The action may have run; check before repeating it.";

pub(super) fn refusal(browser: Browser) -> String {
    format!(
        "Not run: the user pressed Stop in {}. Do not use the browser again in this turn; tell them what you were doing and wait for their answer.",
        browser.name()
    )
}

/// The browser's connection ended (adapter disconnected, window closed, session replaced, lease expired): nobody
/// pressed Stop, and nothing was sent by the call that reads this.
pub(super) fn connection_lost(browser: Browser) -> String {
    format!(
        "Not run: {}'s connection ended, so nothing was sent. Do not use the browser again in this turn; tell the user what you were doing and wait for their answer.",
        browser.name()
    )
}

/// The sentence for a call that finds this browser's work ended before anything was sent.
pub(super) fn stop_text(browser: Browser, cause: Cause) -> String {
    match cause {
        Cause::Person => refusal(browser),
        Cause::ConnectionEnded => connection_lost(browser),
        Cause::FirefoxControlLost => AGENT_FIREFOX_CONTROL_LOST.into(),
    }
}

/// The same, for a call whose action was already sent when its answer was replaced: the action may have run, so
/// the reply says its outcome is unknown and never "Not run".
pub(super) fn stop_unconfirmed(browser: Browser, connection_ended: bool) -> String {
    if connection_ended {
        format!(
            "Outcome unknown: {}'s connection ended before it answered, so the action may have run. Check {} before trying again.",
            browser.name(),
            browser.name()
        )
    } else {
        format!(
            "Outcome unknown: the user pressed Stop in {} while this action was running, so it may have run. Do not use the browser again in this turn; tell the user what you were doing and that its outcome is not confirmed, then wait for their answer.",
            browser.name()
        )
    }
}

/// The turn ended while an action that was already sent waited for its answer.
pub(super) fn ended_unconfirmed(browser: Browser) -> String {
    browser.words("Outcome unknown: this chat's {browser} work ended with this turn while the action was running, so it may have run. Finish the reply; check the browser in the next turn before repeating it.")
}

/// A completed turn cannot regain browser authority; every route gives the same next step.
pub(super) fn ended(browser: Browser) -> String {
    browser.words("Not run: this chat's {browser} work ended with this turn. Finish the reply; the browser can be used again in the next turn.")
}

pub(super) fn turn(shared: &Shared, chat: &str) -> Option<String> {
    let view = shared.store.view(chat)?;
    view.state["turns"].as_array()?.last()?["id"]
        .as_str()
        .map(str::to_owned)
}

pub(super) fn active_turn(shared: &Shared, chat: &str) -> Option<String> {
    let view = shared.store.view(chat)?;
    let turn = view.state["turns"].as_array()?.last()?;
    (turn["status"] == "in_progress")
        .then(|| turn["id"].as_str().map(str::to_owned))
        .flatten()
}

pub(super) fn received(shared: &Arc<Shared>, stopped: &[Stopped]) {
    let current: Vec<_> = stopped
        .iter()
        .filter(|stop| turn(shared, &stop.chat) == stop.turn)
        .cloned()
        .collect();
    let claimed = shared.chrome_control.person_stopped(&current);
    for stop in claimed {
        let Some(turn) = &stop.turn else { continue };
        if active_turn(shared, &stop.chat).as_ref() != Some(turn) {
            continue;
        }
        let shared = shared.clone();
        tokio::spawn(async move {
            // No await between this check and execute's Stop invalidation. Vibe also checks expectedTurnId.
            if active_turn(&shared, &stop.chat) != stop.turn {
                return;
            }
            let _ = shared.store.apply(vw_session::Notification::new(
                "warning",
                json!({
                    "sessionId":stop.chat, "turnId":stop.turn,
                    "warning":{"code":"browser_stopped", "message":notice(&stop)}
                }),
            ));
            let core = Core { shared };
            let command = Command::InterruptTurn {
                session_id: stop.chat,
                expected_turn_id: stop.turn.unwrap_or_default(),
            };
            if let Err(error) = core.execute(Origin::Ui, command).await {
                tracing::warn!(method = ?error.method, code = ?error.code, "Browser Stop interrupt failed");
            }
        });
    }
}

/// The helper answers `CONTROL_SUSPENDED` for every session that is not active. The person's Stop in the browser
/// reaches Vibe Work only with the next status poll, so a call sent just after it can come back first. One fresh
/// status read records a Stop the helper already holds; the call's own `finish` then gives the person-stop refusal.
pub(super) async fn read_stop_behind(
    shared: &Arc<Shared>,
    tool: &str,
    answer: &super::owner::Answer,
) {
    if tool != "chrome_execute" || !not_executed(answer) {
        return;
    }
    let started = tokio::time::Instant::now();
    let status = shared.chrome_control.owner.call("chrome_status", json!({}));
    if let Ok(status) = tokio::time::timeout(std::time::Duration::from_secs(3), status).await {
        super::owner::update_work(&Arc::downgrade(shared), status.value(), started);
    }
}

/// The helper refused the call because its session is suspended (the person's Stop reached it first): nothing of
/// the call ran. Typed by the helper's error code, never by its words.
fn not_executed(answer: &super::owner::Answer) -> bool {
    let super::owner::Answer::Helper(value) = answer else {
        return false;
    };
    let body = &value["structuredContent"];
    body["error"]["code"] == "CONTROL_SUSPENDED" || body["hostError"]["code"] == "CONTROL_SUSPENDED"
}

/// The turn and stop intent of one helper call, captured before sending and checked before binding its result.
pub(super) struct PendingCall {
    pub turn: Option<String>,
    active: Option<String>,
    generation: u64,
    binding_generation: u64,
    browser_generations: [u64; 4],
    stop: Option<String>,
    open: bool,
    profile: Option<(String, u64)>,
}

impl PendingCall {
    pub(super) fn new(shared: &Shared, chat: &str, tool: &str, args: &Value) -> Self {
        let stop = (tool == "chrome_session"
            && matches!(args["action"].as_str(), Some("stop" | "delete")))
        .then(|| args["sessionId"].as_str().map(str::to_owned))
        .flatten();
        if let Some(id) = &stop {
            shared
                .chrome_control
                .work
                .lock_or_recover()
                .ask_stop(id, chat);
        }
        Self {
            turn: turn(shared, chat),
            active: active_turn(shared, chat),
            generation: crate::stops::generation(shared, chat),
            binding_generation: super::profile_bindings::generation(&shared.chrome_control, chat),
            browser_generations: [
                Browser::Chrome,
                Browser::Edge,
                Browser::Safari,
                Browser::Firefox,
            ]
            .map(|browser| shared.chrome_control.browser_generation(browser)),
            stop,
            open: tool == "chrome_session" && args["action"] == "open",
            profile: super::receipt::profile(shared, tool, args).map(|id| {
                let generation = shared
                    .chrome_control
                    .profiles
                    .lock_or_recover()
                    .generation(&id);
                (id, generation)
            }),
        }
    }

    /// Why this call's reply must be refused, for a call whose action was not sent yet.
    pub(super) fn refusal(&self, shared: &Shared, chat: &str, browser: Browser) -> Option<String> {
        self.reason(shared, chat, browser, false)
    }

    /// The same for a call whose action may have been sent: a Stop or an ended connection says "Outcome unknown".
    pub(super) fn refusal_after_send(
        &self,
        shared: &Shared,
        chat: &str,
        browser: Browser,
    ) -> Option<String> {
        self.reason(shared, chat, browser, true)
    }

    fn reason(&self, shared: &Shared, chat: &str, browser: Browser, sent: bool) -> Option<String> {
        // After the action was sent, every reason starts with the unknown-outcome start and says the action may have
        // run: the reason alone ("was switched off", "changed browser profiles") does not tell that.
        let say = |text: String| {
            if sent {
                format!("{} {text} {MAY_HAVE_RUN}", wire::UNKNOWN_OUTCOME)
            } else {
                text
            }
        };
        if self.binding_generation
            != super::profile_bindings::generation(&shared.chrome_control, chat)
        {
            return Some(say("This chat changed browser profiles; the old result is unconfirmed. Check the selected profile before continuing.".into()));
        }
        let revoked = self.profile.as_ref().filter(|(id, generation)| {
            *generation
                != shared
                    .chrome_control
                    .profiles
                    .lock_or_recover()
                    .generation(id)
        });
        if let Some((id, _)) = revoked {
            return Some(say(format!(
                "{} was switched off; the result is unconfirmed. Check this profile before trying again.",
                super::profiles::label(&shared.chrome_control, id)
            )));
        }
        if self.browser_disabled(shared, browser) {
            return Some(say(format!(
                "{} work was stopped by its switch. Open a fresh {} browser session after it is enabled.",
                browser.short_name(),
                browser.short_name()
            )));
        }
        shared
            .chrome_control
            .person_stop(chat, browser, self.turn.as_deref())
            .map(|cause| {
                if sent {
                    stop_unconfirmed(browser, cause.connection_ended())
                } else {
                    stop_text(browser, cause)
                }
            })
    }

    fn browser_disabled(&self, shared: &Shared, browser: Browser) -> bool {
        let index = match browser {
            Browser::Chrome => 0,
            Browser::Firefox => 3,
            Browser::Edge => 1,
            Browser::Safari => 2,
        };
        self.browser_generations[index] != shared.chrome_control.browser_generation(browser)
    }

    /// Admits the helper's answer for a call whose action was sent: a Stop or a turn that ended meanwhile replaces
    /// the answer with a sentence that says the outcome is unknown.
    pub(super) fn finish(
        &self,
        shared: &Shared,
        chat: &str,
        browser: Browser,
        answer: &super::owner::Answer,
    ) -> Result<(), String> {
        self.admit(shared, chat, browser, answer, true)
    }

    /// The same checks before anything of the action was sent: a refusal then says "Not run".
    pub(super) fn check_before_send(
        &self,
        shared: &Shared,
        chat: &str,
        browser: Browser,
        answer: &super::owner::Answer,
    ) -> Result<(), String> {
        self.admit(shared, chat, browser, answer, false)
    }

    fn admit(
        &self,
        shared: &Shared,
        chat: &str,
        browser: Browser,
        answer: &super::owner::Answer,
        sent: bool,
    ) -> Result<(), String> {
        // The helper's own refusal for a suspended session (the person's Stop) ran nothing of the call.
        let sent = sent && !not_executed(answer);
        if let Some(id) = &self.stop
            && let super::owner::Answer::Helper(value) = answer
            && (value["isError"] == true || value["structuredContent"]["error"].is_object())
        {
            shared
                .chrome_control
                .work
                .lock_or_recover()
                .stop_refused(id, chat);
        }
        // One pass over the invalidators: `refusal` covers the profile binding, the profile and browser switches and
        // the person's Stop (in that order); the rest end the turn's authority without a reason of their own.
        let refused = self.reason(shared, chat, browser, sent);
        if refused.is_some()
            || self.generation != crate::stops::generation(shared, chat)
            || self.active != active_turn(shared, chat)
            || shared.store.view(chat).is_none()
        {
            // A late open belongs to the old turn. Release only its result, never the next turn's sessions.
            if self.open
                && let Some(id) = answer.value()["structuredContent"]["sessionId"].as_str()
            {
                shared
                    .chrome_control
                    .owner
                    .control(json!({"action":"stop","sessionId":id}));
            }
            return Err(refused.unwrap_or_else(|| {
                if sent {
                    ended_unconfirmed(browser)
                } else {
                    ended(browser)
                }
            }));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "stop_admission_tests.rs"]
mod admission_tests;

#[cfg(test)]
mod reason_tests {
    use super::*;
    use serde_json::json;

    async fn call() -> (crate::Core, PendingCall) {
        let core = crate::offline_core::start_with("post-send-reasons", |config, root| {
            config.chrome_control.package = Some(root.join("package"));
        })
        .await;
        let _ = core
            .shared
            .store
            .load(
                json!({"session":{"id":"s"},"history":[],"turns":[]}),
                vw_session::LoadKind::New,
            )
            .unwrap();
        let pending = PendingCall::new(
            &core.shared,
            "s",
            "chrome_execute",
            &json!({"sessionId":"t","action":"page.read"}),
        );
        (core, pending)
    }

    /// Every reason a call whose action was already sent can be refused for starts with "Outcome unknown:" and ends
    /// with the sentence that says the action may have run; before the send the reasons stay bare (the adapter
    /// labels them "Not run").
    #[tokio::test]
    async fn every_reason_after_the_send_says_the_action_may_have_run() {
        for reason in ["binding", "profile", "switch"] {
            let (core, mut pending) = call().await;
            match reason {
                "binding" => pending.binding_generation += 1,
                "profile" => pending.profile = Some(("chrome:p".to_owned(), u64::MAX)),
                _ => pending.browser_generations = [u64::MAX; 4],
            }
            let after = pending
                .refusal_after_send(&core.shared, "s", Browser::Chrome)
                .expect(reason);
            assert!(after.starts_with("Outcome unknown:"), "{reason}: {after}");
            assert!(after.ends_with(MAY_HAVE_RUN), "{reason}: {after}");
            let before = pending
                .refusal(&core.shared, "s", Browser::Chrome)
                .expect(reason);
            assert!(!before.contains("may have run"), "{reason}: {before}");
            assert!(
                !before.starts_with("Outcome unknown:"),
                "{reason}: {before}"
            );
            core.shutdown().await;
        }
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    use vw_agent_tools::wire::{MAY_HAVE_RUN_STARTS, NOT_DONE_STARTS};

    /// A Stop or a No that came before anything was sent says nothing was done: it starts in that group, never in
    /// the group "ran or may have run". Nothing is decided from these words; they only have to be true.
    #[test]
    fn a_stop_or_decline_before_anything_was_sent_starts_in_the_nothing_was_done_group() {
        let mut texts = vec![
            vw_browser::STOPPED.to_owned(),
            vw_ask::DECLINED.to_owned(),
            vw_agent_tools::hook::DECLINED.to_owned(),
            vw_agent_tools::hook::PROCESS_DECLINED.to_owned(),
        ];
        let mut after_send = Vec::new();
        for browser in [
            Browser::Chrome,
            Browser::Edge,
            Browser::Safari,
            Browser::Firefox,
        ] {
            texts.push(refusal(browser));
            texts.push(ended(browser));
            for cause in [Cause::Person, Cause::ConnectionEnded] {
                texts.push(stop_text(browser, cause));
                after_send.push(stop_unconfirmed(browser, cause.connection_ended()));
            }
            after_send.push(ended_unconfirmed(browser));
        }
        texts.push(stop_text(Browser::Firefox, Cause::FirefoxControlLost));
        after_send.push(stop_unconfirmed(Browser::Firefox, true));
        let starts = |text: &str, group: &[&str]| group.iter().any(|start| text.starts_with(start));
        for text in texts {
            assert!(starts(&text, &NOT_DONE_STARTS), "{text}");
            assert!(!starts(&text, &MAY_HAVE_RUN_STARTS), "{text}");
        }
        // After the action was sent the same events say the outcome is unknown: the group "ran or may have run".
        for text in after_send {
            assert!(starts(&text, &MAY_HAVE_RUN_STARTS), "{text}");
            assert!(!starts(&text, &NOT_DONE_STARTS), "{text}");
        }
    }
}
