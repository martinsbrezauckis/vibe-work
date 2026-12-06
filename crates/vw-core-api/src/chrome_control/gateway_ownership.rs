//! Whether a Chrome session id belongs to this chat, and the refusal the agent reads when it does not.
use crate::chrome_control::agent_browser::{self, Browser};
use crate::chrome_control::browser_text::Fixed;
use crate::core::Shared;
use serde_json::{Value, json};
use vw_platform::sync::LockRecover;
use vw_vocabulary::texts::AGENT_FIREFOX_CONTROL_LOST;

pub(in crate::chrome_control) fn validate_session(
    shared: &Shared,
    session: &str,
    tool: &str,
    args: &Value,
) -> Result<(), String> {
    if let Some(task) = args["sessionId"].as_str() {
        let owner = shared
            .chrome_control
            .tasks
            .lock_or_recover()
            .get(task)
            .cloned();
        if owner.as_deref() != Some(session) {
            // Ask-mode consent, login and batch preparation return this refusal without `call`'s browser
            // mapping, so it names the session's own browser here.
            let browser = agent_browser::selected(shared, session, tool, args);
            return Err(refusal(shared, session, task, owner.as_deref(), browser));
        }
    } else if tool == "chrome_execute" {
        let browser = agent_browser::selected(shared, session, tool, args);
        return Err(Fixed::OpenSessionFirst.text(browser));
    }
    Ok(())
}

/// A lease or support refusal while the card says nothing usable is connected: the card's diagnosis and the person's
/// step replace it (an old session id after Chrome disconnected says why Chrome is unavailable, not "unknown id").
/// Another chat's session keeps its own refusal ([`Fixed::OtherChat`]): it is a fact about ownership, never about
/// the connection, so it stays the answer while nothing is connected too.
pub(super) fn lease_refusal(
    shared: &Shared,
    browser: Browser,
    live: bool,
    reason: String,
) -> Result<Value, String> {
    if reason == AGENT_FIREFOX_CONTROL_LOST {
        let mut answer = super::super::owner::own(
            AGENT_FIREFOX_CONTROL_LOST,
            super::super::person_stop::FIREFOX_CONTROL_LOST,
        );
        answer.value_mut()["structuredContent"]["profileId"] =
            json!(super::super::profiles::AGENT_FIREFOX);
        return Ok(json!({"vwMcpResult":answer.into_value()}));
    }
    // `validate_session` names the session's own browser, so match the ownership refusal in every browser's words.
    if [
        Browser::Chrome,
        Browser::Edge,
        Browser::Safari,
        Browser::Firefox,
    ]
    .into_iter()
    .any(|named| reason == Fixed::OtherChat.text(named))
    {
        return Err(reason);
    }
    crate::chrome_control::availability::refusal(shared, browser, live).ok_or(reason)
}

/// Why `task` is not this chat's live session, in the words the agent reads: this chat's own session that is not
/// retained after a turn says what ended it; a known session of another chat says so; any other id is unknown.
fn refusal(
    shared: &Shared,
    session: &str,
    task: &str,
    owner: Option<&str>,
    browser: Browser,
) -> String {
    if owner.is_some() {
        return Fixed::OtherChat.text(browser);
    }
    let chrome = &shared.chrome_control;
    let shown = {
        let work = chrome.work.lock_or_recover();
        if work.firefox_control_lost(task, session) {
            return AGENT_FIREFOX_CONTROL_LOST.to_owned();
        }
        if work.last_tab_closed(task, session) {
            return Fixed::LastTabClosed.text(browser);
        }
        work.chat_of(task).map(|chat| {
            (
                chat == session,
                work.state_of(task, chat).unwrap_or_default().to_owned(),
                work.lowered(task),
                work.closed_by_agent(task, chat),
            )
        })
    };
    match shown {
        Some((true, _, _, true)) => format!(
            "Not run: this chat's {} browser session ended by close_browser. Open a new browser session with chrome_session.",
            browser.name()
        ),
        Some((true, state, _, false)) if state == "disconnected" => {
            let profile = shared
                .chrome_control
                .work
                .lock_or_recover()
                .profile_of(task)
                .map(str::to_owned)
                .or_else(|| {
                    super::super::profile_bindings::session_profile(&shared.chrome_control, task)
                });
            let hint = profile.map_or_else(String::new, |profile| format!(
                " End this chat's hold with chrome_session close_browser (profileId {profile}), then open a new browser session."
            ));
            format!("{}{hint}", Fixed::LostConnection.text(browser))
        }
        Some((true, _, true, false)) => Fixed::ModeLowered.text(browser),
        Some((true, _, false, false)) => Fixed::Stopped.text(browser),
        Some((false, _, _, _)) => Fixed::OtherChat.text(browser),
        // After an app restart an opaque old ID has no browser binding. The browser that
        // happens to be connected or selected in this chat cannot name that missing session.
        None => {
            "Not run: no browser session with this id; open one with chrome_session.".to_owned()
        }
    }
}

#[cfg(all(test, feature = "your-firefox"))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn firefox_connection_loss_lease_refusal_names_bound_profile() {
        let core = crate::chrome_control::person_stop_tests::fixture(
            "firefox-connection-loss-lease-refusal",
            super::super::super::profiles::AGENT_FIREFOX,
        )
        .await;
        let answer = lease_refusal(
            &core.shared,
            Browser::Firefox,
            false,
            AGENT_FIREFOX_CONTROL_LOST.to_owned(),
        )
        .expect("core returns a structured refusal");
        let result = &answer["vwMcpResult"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"][0]["text"], AGENT_FIREFOX_CONTROL_LOST);
        assert_eq!(
            result["structuredContent"],
            json!({"profileId":super::super::super::profiles::AGENT_FIREFOX,
                "error":{"code":super::super::super::person_stop::FIREFOX_CONTROL_LOST,
                    "message":AGENT_FIREFOX_CONTROL_LOST}})
        );
        core.shutdown().await;
    }
}

#[cfg(test)]
mod last_tab_tests {
    use super::*;

    /// The final-close receipt ends the session with `LAST_TAB_CLOSED`. The agent's next call on that session must
    /// hear that its last tab was closed, never that the user pressed Stop.
    #[tokio::test]
    async fn a_read_after_the_last_tab_close_says_why_the_session_ended() {
        for (profile, browser) in [("chrome:p", Browser::Chrome), ("edge:p", Browser::Edge)] {
            let core =
                crate::chrome_control::person_stop_tests::fixture("last-tab-refusal", profile)
                    .await;
            crate::chrome_control::owner::update_work_for_test(
                &core.shared,
                &json!({"structuredContent":{"sessions":[
                    {"sessionId":"task-a","state":"stopped","suspensionReason":"LAST_TAB_CLOSED"},
                    {"sessionId":"task-b","state":"active","suspensionReason":null}
                ]}}),
            );
            let words = refusal(&core.shared, "a", "task-a", None, browser);
            assert!(words.contains("last tab was closed"), "{profile}: {words}");
            assert!(words.contains("chrome_session"), "{profile}: {words}");
            assert!(!words.contains("was stopped"), "{profile}: {words}");
            core.shutdown().await;
        }
    }
}
