//! Bounded reconnect wait before browser actions. Uses trusted pairing; never retries an action already sent.
use super::{AddonState, agent_browser::Browser};
use crate::core::Shared;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use vw_platform::sync::LockRecover;

// No separate Chrome reconnect bound existed: the helper RPC deadline is 35 s, the batch deadline 25 s.
// A short shared wait leaves both budgets room for the action and its receipt.
const WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);

/// One visible wake page per lost browser connection, reset only by a confirmed native connection.
#[derive(Default)]
pub(super) struct Wake(Mutex<[bool; 2]>);

impl Wake {
    fn take(&self, browser: Browser) -> bool {
        let mut attempts = self.0.lock_or_recover();
        let attempted = &mut attempts[usize::from(browser == Browser::Edge)];
        !std::mem::replace(attempted, true)
    }

    pub(super) fn observe(&self, data: &Value) {
        if let Some(profiles) = data["profiles"].as_array() {
            let mut attempts = self.0.lock_or_recover();
            for browser in [Browser::Chrome, Browser::Edge] {
                if profiles.iter().any(|p| {
                    p["connected"] == true
                        && p["profileId"]
                            .as_str()
                            .is_some_and(|id| browser.owns_profile(id))
                }) {
                    attempts[usize::from(browser == Browser::Edge)] = false;
                }
            }
        }
    }

    pub(super) fn clear(&self) {
        *self.0.lock_or_recover() = [false; 2];
    }
}

pub(super) fn retry(browser: Browser) -> Value {
    let mut view = super::addon::view_for(AddonState::Connecting, super::setup::ABSENT, browser);
    super::addon::reconnecting_for(&mut view, true, browser);
    let instruction = view.instruction;
    let mut answer =
        super::owner::own(&format!("Not run: {instruction}"), "EXTENSION_UNRESPONSIVE")
            .into_value();
    // No action was sent during the reconnect wait. A later retry can use the recovered connection;
    // the instruction asks for the person's help only if the connection stays down.
    answer["structuredContent"]["retryable"] = json!(true);
    answer["structuredContent"]["addon"] = json!({
        "state":view.label, "stateCode":view.state, "instruction":instruction,
    });
    json!({"vwMcpResult":answer})
}

/// Consecutive opens the helper answered "not ready" while the browser stayed connected, per browser. A port that
/// has just rebound answers once and then opens; a browser that keeps refusing every start (its extension holds them
/// until earlier cleanup is confirmed) is not reconnecting, so a repeat gets [`unconfirmed`] instead of a retry.
#[derive(Default)]
pub(super) struct NotReady(Mutex<[u8; 2]>);

impl NotReady {
    /// Records one more not-ready open of `browser`; true from the second in a row.
    pub(super) fn repeated(&self, browser: Browser) -> bool {
        let mut counts = self.0.lock_or_recover();
        let count = &mut counts[usize::from(browser == Browser::Edge)];
        *count = count.saturating_add(1);
        *count > 1
    }

    /// An open of `browser` that the helper did not refuse as not ready.
    pub(super) fn opened(&self, browser: Browser) {
        self.0.lock_or_recover()[usize::from(browser == Browser::Edge)] = 0;
    }
}

/// The browser is connected but again did not confirm a new session: the person's step, not a retry. Carries no
/// connecting state, so no reconnect wait is registered for a browser that never disconnected.
pub(super) fn unconfirmed(browser: Browser) -> Value {
    let instruction = browser
        .words("{yourBrowser} is connected, but {fullBrowser} did not confirm a new browser session. Ask the user to open {extension} from the {browser} toolbar, choose Settings, then Connection > Check connection; if it still fails, ask the user to restart {browser}. Do not retry before that.")
        .replace("{extension}", vw_vocabulary::label("workNames", "chromeExtension"));
    let mut answer =
        super::owner::own(&format!("Not run: {instruction}"), "SESSION_NOT_READY").into_value();
    answer["structuredContent"]["retryable"] = json!(false);
    json!({"vwMcpResult":answer})
}

/// The helper has not accepted an action yet and its session is still reconnecting.
pub(super) fn pending(browser: Browser) -> Value {
    let instruction = format!(
        "{} is reconnecting; try again in a few seconds",
        browser.name()
    );
    let mut answer =
        super::owner::own(&format!("Not run: {instruction}"), "SESSION_NOT_READY").into_value();
    answer["structuredContent"]["retryable"] = json!(true);
    answer["structuredContent"]["addon"] = json!({
        "state":"Reconnecting", "stateCode":AddonState::Connecting, "instruction":instruction,
    });
    json!({"vwMcpResult":answer})
}

pub(super) fn stopped(shared: &Shared, session: &str, browser: Browser) -> Result<(), String> {
    if let Some(cause) = shared.chrome_control.person_stop(
        session,
        browser,
        super::person_stop::turn(shared, session).as_deref(),
    ) {
        return Err(super::person_stop::stop_text(browser, cause));
    }
    Ok(())
}

pub(super) async fn wait(
    shared: &Arc<Shared>,
    session: &str,
    browser: Browser,
) -> Result<Option<Value>, String> {
    // The owner already has a live helper connection, so there is no reconnect wait to diagnose.
    if super::availability::live(shared, browser)
        || !browser.reconnectable(shared)
        || browser.addon(shared).state != AddonState::Connecting
    {
        return Ok(None);
    }
    let generation = crate::stops::generation(shared, session);
    let deadline = super::deadline::until(WAIT);
    tracing::debug!(browser = browser.id(), "Browser reconnect wait started");
    active(shared, session, browser, generation)?;
    wake(shared, session, browser, generation, deadline).await;
    loop {
        active(shared, session, browser, generation)?;
        if !browser.reconnectable(shared) {
            return Ok(super::availability::refusal(shared, browser, false));
        }
        match browser.addon(shared).state {
            AddonState::SwitchedOff
            | AddonState::UpdateNeeded
            | AddonState::OtherOwner
            | AddonState::NotPaired
            | AddonState::Unavailable => {
                return Ok(super::availability::refusal(shared, browser, false));
            }
            _ => {}
        }
        let status = tokio::time::timeout_at(
            deadline,
            shared.chrome_control.owner.call("chrome_status", json!({})),
        )
        .await;
        active(shared, session, browser, generation)?;
        if status.is_ok() && super::availability::live(shared, browser) {
            tracing::debug!(browser = browser.id(), "Browser reconnect wait completed");
            return Ok(None);
        }
        if tokio::time::Instant::now() >= deadline {
            tracing::debug!(browser = browser.id(), "Browser reconnect wait expired");
            return Ok(Some(retry(browser)));
        }
        tokio::time::sleep_until((tokio::time::Instant::now() + POLL).min(deadline)).await;
    }
}

fn known_extension(shared: &Shared, browser: Browser) -> bool {
    if shared.chrome_control.config.is_macos() {
        // The extension's earlier pairing is our evidence; its protected profile cannot be inspected.
        browser.was_paired(shared)
    } else {
        !super::installation::profiles(shared, browser).is_empty()
    }
}

async fn wake(
    shared: &Arc<Shared>,
    session: &str,
    browser: Browser,
    generation: u64,
    deadline: tokio::time::Instant,
) {
    let config = &shared.chrome_control.config;
    let injected = match browser {
        Browser::Chrome => config.launcher.is_some(),
        Browser::Edge => config.edge_launcher.is_some(),
        Browser::Safari | Browser::Firefox => return,
    };
    if !injected && !known_extension(shared, browser) {
        return;
    }
    let weak = Arc::downgrade(shared);
    let session = session.to_owned();
    let launch = tokio::task::spawn_blocking(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let config = &shared.chrome_control.config;
        if !injected
            && !match browser {
                Browser::Chrome => super::browser::running(config),
                Browser::Edge => super::browser::edge_running(config),
                Browser::Safari | Browser::Firefox => false,
            }
        {
            return;
        }
        if active(&shared, &session, browser, generation).is_err()
            || tokio::time::Instant::now() >= deadline
        {
            return;
        }
        if !shared.chrome_control.owner.wake.take(browser) {
            return;
        }
        let config = &shared.chrome_control.config;
        let url = format!(
            "chrome-extension://{}/ui.html?surface=panel",
            config.extension_id
        );
        // The extension page sends a runtime message, waking MV3 without debugger access or new permissions.
        // This does not change the requested profile or replay an action whose outcome is unknown.
        let result = match browser {
            Browser::Chrome => super::browser::open(config, &url),
            Browser::Edge => super::browser::open_edge(config, &url),
            Browser::Safari | Browser::Firefox => return,
        };
        if let Err(error) = result {
            tracing::debug!(%error, browser = browser.id(), "Browser wake failed");
        }
    });
    let _ = tokio::time::timeout_at(deadline, launch).await;
}

fn active(shared: &Shared, session: &str, browser: Browser, generation: u64) -> Result<(), String> {
    stopped(shared, session, browser)?;
    if generation != crate::stops::generation(shared, session)
        || shared.store.view(session).is_none()
    {
        return Err(super::person_stop::ended(browser));
    }
    Ok(())
}

#[cfg(all(test, feature = "your-edge"))]
#[path = "reconnect_wake_tests.rs"]
mod wake_tests;

#[cfg(all(test, feature = "your-edge"))]
#[tokio::test]
async fn live_browser_skips_reconnect_card_read() {
    let core = super::output_tests::core("live-reconnect-card-read").await;
    let chrome = &core.shared.chrome_control;
    chrome
        .edge_paired_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    chrome.owner.edge_pairing.lock().unwrap().0 = super::PairingState::Paired;
    assert!(Browser::Edge.reconnectable(&core.shared));
    assert!(super::availability::live(&core.shared, Browser::Edge));
    super::agent_browser::ADDON_READS.with(|reads| reads.set(0));
    assert!(
        wait(&core.shared, "s", Browser::Edge)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        super::agent_browser::ADDON_READS.with(std::cell::Cell::get),
        0,
        "a connected browser has no reconnect wait to diagnose"
    );
    core.shutdown().await;
}
