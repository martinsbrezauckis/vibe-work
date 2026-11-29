//! App-owned launch of a paired, closed browser before any action is sent. Navigation runs in Accept edits;
//! the gateway waits for the real helper connection. One launch is shared by concurrent chats, never their windows.
use super::{AddonState, agent_browser::Browser};
use crate::core::Shared;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use vw_platform::sync::LockRecover;

const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

enum Attempt {
    Pending(u64),
    Finished(Result<(), String>),
}
#[derive(Default)]
struct State {
    next: u64,
    attempts: [Option<Attempt>; 2],
}
/// A failed or timed-out launch is not repeated until a live connection is observed.
#[derive(Default)]
pub(super) struct Attempts(Mutex<State>);
impl Attempts {
    pub(super) fn connected(&self, shared: &Shared) {
        let mut state = self.0.lock_or_recover();
        for browser in [Browser::Chrome, Browser::Edge] {
            if super::availability::live(shared, browser) {
                state.attempts[usize::from(browser == Browser::Edge)] = None;
            }
        }
    }
    pub(super) fn clear(&self) {
        self.0.lock_or_recover().attempts = [None, None];
    }
    fn pending(&self, browser: Browser) -> bool {
        self.0.lock_or_recover().attempts[usize::from(browser == Browser::Edge)].is_some()
    }
    fn begin(&self, shared: &Shared, browser: Browser) -> Option<u64> {
        let mut state = self.0.lock_or_recover();
        let index = usize::from(browser == Browser::Edge);
        if state.attempts[index].is_some() || super::availability::live(shared, browser) {
            return None;
        }
        state.next += 1;
        let id = state.next;
        state.attempts[index] = Some(Attempt::Pending(id));
        Some(id)
    }
    fn finish(&self, browser: Browser, id: u64, result: Result<(), String>) {
        let mut state = self.0.lock_or_recover();
        let attempt = &mut state.attempts[usize::from(browser == Browser::Edge)];
        if matches!(attempt, Some(Attempt::Pending(current)) if *current == id) {
            *attempt = Some(Attempt::Finished(result));
        }
    }
    fn abandon_unstarted(&self, browser: Browser, id: u64) {
        let mut state = self.0.lock_or_recover();
        let attempt = &mut state.attempts[usize::from(browser == Browser::Edge)];
        if matches!(attempt, Some(Attempt::Pending(current)) if *current == id) {
            *attempt = None;
        }
    }
    fn error(&self, browser: Browser) -> Option<String> {
        match &self.0.lock_or_recover().attempts[usize::from(browser == Browser::Edge)] {
            Some(Attempt::Finished(Err(reason))) => Some(reason.clone()),
            _ => None,
        }
    }
}

fn needed(shared: &Shared, browser: Browser) -> bool {
    matches!(browser, Browser::Chrome | Browser::Edge)
        && shared.chrome_control.config.available()
        && browser.enabled(shared)
        && browser.reconnectable(shared)
        && !super::availability::live(shared, browser)
        && match browser.addon(shared).state {
            AddonState::ChromeClosed => true,
            AddonState::Connecting => shared.chrome_control.owner.starts.pending(browser),
            _ => false,
        }
}

fn active(shared: &Shared, session: &str, browser: Browser, generation: u64) -> Result<(), String> {
    super::reconnect::stopped(shared, session, browser)?;
    if generation != crate::stops::generation(shared, session)
        || shared.store.view(session).is_none()
    {
        return Err(super::person_stop::ended(browser));
    }
    super::check::authorize(
        shared,
        session,
        "chrome_session",
        &json!({"action":"open","profileId":browser.id()}),
    )?;
    Ok(())
}

fn failure(browser: Browser, code: &str, reason: &str) -> Value {
    let recovery = browser.words("Open {fullBrowser}, check that {extension} is on, then try again. Do not start the browser with process or shell tools.")
        .replace("{extension}", vw_vocabulary::label("workNames", "chromeExtension"));
    let instruction = format!("{reason} {recovery}");
    let mut answer = super::owner::own(&format!("Not run: {instruction}"), code).into_value();
    answer["structuredContent"]["addon"] = json!({
        "stateCode":if code == "BROWSER_CONNECT_TIMEOUT" { "connecting" } else { "chromeClosed" },
        "instruction":instruction,
    });
    json!({"vwMcpResult":answer})
}

/// Runs only after the gateway's current mode and ownership checks.
pub(super) async fn wait(
    shared: &Arc<Shared>,
    session: &str,
    browser: Browser,
) -> Result<Option<Value>, String> {
    if !needed(shared, browser) {
        return Ok(None);
    }
    let generation = crate::stops::generation(shared, session);
    active(shared, session, browser, generation)?;
    let deadline = super::deadline::until(WAIT);
    if tokio::time::Instant::now() >= deadline {
        return Ok(Some(failure(
            browser,
            "BROWSER_CONNECT_TIMEOUT",
            &browser.words("This browser step reached its time limit before Vibe Work could open {fullBrowser}."),
        )));
    }
    if let Some(id) = shared.chrome_control.owner.starts.begin(shared, browser) {
        let weak = Arc::downgrade(shared);
        let chat = session.to_owned();
        tokio::task::spawn_blocking(move || {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let ready = (|| -> Result<bool, String> {
                active(&shared, &chat, browser, generation)?;
                if super::availability::live(&shared, browser) {
                    return Ok(false);
                }
                if !browser.reconnectable(&shared)
                    || !matches!(
                        browser.addon(&shared).state,
                        AddonState::ChromeClosed | AddonState::Connecting
                    )
                {
                    return Err("The browser connection changed before it could be opened".into());
                }
                Ok(true)
            })();
            let starts = &shared.chrome_control.owner.starts;
            match ready {
                Ok(true) if tokio::time::Instant::now() >= deadline => {
                    starts.abandon_unstarted(browser, id);
                }
                Ok(true) => {
                    starts.finish(browser, id, super::browser::open_paired(&shared, browser));
                }
                Ok(false) | Err(_) => starts.abandon_unstarted(browser, id),
            }
        });
    }
    loop {
        active(shared, session, browser, generation)?;
        let _ = tokio::time::timeout_at(
            deadline,
            shared.chrome_control.owner.call("chrome_status", json!({})),
        )
        .await;
        active(shared, session, browser, generation)?;
        if super::availability::live(shared, browser) {
            return Ok(None);
        }
        if let Some(reason) = shared.chrome_control.owner.starts.error(browser) {
            return Ok(Some(failure(
                browser,
                "BROWSER_LAUNCH_FAILED",
                &format!("{reason}."),
            )));
        }
        if !needed(shared, browser) {
            return Ok(super::availability::refusal(shared, browser, false));
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(Some(failure(browser, "BROWSER_CONNECT_TIMEOUT", &browser.words("Vibe Work asked {fullBrowser} to open, but its extension did not connect before this step's time limit."))));
        }
        tokio::time::sleep_until((tokio::time::Instant::now() + POLL).min(deadline)).await;
    }
}

#[cfg(test)]
mod wording_tests {
    use super::*;

    #[tokio::test]
    async fn ended_work_names_its_browser_and_keeps_the_recovery_instruction() {
        for browser in [Browser::Chrome, Browser::Edge] {
            let core =
                crate::offline_core::start(&format!("ended-browser-work-{}", browser.id())).await;
            let generation = crate::stops::generation(&core.shared, "a").wrapping_add(1);
            let error = active(&core.shared, "a", browser, generation).unwrap_err();
            assert_eq!(
                error,
                format!(
                    "Not run: this chat's {} work ended with this turn. Finish the reply; the browser can be used again in the next turn.",
                    browser.short_name()
                )
            );
            core.shutdown().await;
        }
    }
}

#[cfg(all(test, feature = "your-edge"))]
mod expired_attempt_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn expired_deadline_does_not_spend_an_unstarted_browser_launch() {
        for browser in [Browser::Chrome, Browser::Edge] {
            let launches = Arc::new(AtomicUsize::new(0));
            let recorded = launches.clone();
            let core = super::super::browser_start_tests::fixture(
                &format!("expired-browser-launch-{}", browser.id()),
                browser,
                Arc::new(move |_| {
                    recorded.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
            )
            .await;
            let past = tokio::time::Instant::now() - Duration::from_millis(1);
            let reply = super::super::deadline::test_scope(past, wait(&core.shared, "a", browser))
                .await
                .unwrap()
                .expect("an expired step has a browser-specific reply");
            let expected = format!(
                "before Vibe Work could open {}",
                browser.words("{fullBrowser}")
            );
            assert!(reply.to_string().contains(&expected), "{reply}");
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert_eq!(launches.load(Ordering::SeqCst), 0);
            assert!(
                !core.shared.chrome_control.owner.starts.pending(browser),
                "an expired call must leave a never-started launch retryable: {}",
                browser.id()
            );
            assert!(
                core.shared
                    .chrome_control
                    .owner
                    .starts
                    .begin(&core.shared, browser)
                    .is_some(),
                "the next call may attempt the launch: {}",
                browser.id()
            );
            core.shutdown().await;
        }
    }
}
