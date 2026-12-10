//! Helper notification and status observations owned by the browser connection.
//! Called by the owner pipe loop and status readers; uses the existing pairing/work state and UI events.
//! Observations never grant authority or replay requests.
use super::super::{PairingState, agent_browser::Browser};
use super::pairing;
use crate::core::Shared;
use serde_json::{Value, json};
#[cfg(test)]
use std::sync::Arc;
use std::sync::Weak;
use vw_platform::sync::LockRecover;

pub(in crate::chrome_control) fn publish(shared: &Shared) {
    shared.emit(crate::CoreEvent::ChromeControl {
        view: super::super::commands::view(shared),
    });
}

pub(in crate::chrome_control) fn observe(shared: &Weak<Shared>, message: &Value) -> Result<(), ()> {
    let Some(shared) = shared.upgrade() else {
        return Err(());
    };
    #[cfg(feature = "your-safari")]
    if message["method"] == "notifications/owner/safariAction" {
        super::super::safari_service::observe(&shared, &message["params"]);
    }
    if message["method"] == "notifications/owner/safari"
        && let Some(state) = message["params"]["state"].as_str()
    {
        super::super::safari::connection(&shared, state);
    }
    if message["method"] == "notifications/owner/pairingApproval" {
        super::super::pairing_approval::observe(&shared, &message["params"]);
    }
    if message["method"] == "notifications/owner/frameControl" {
        super::super::frames::observe_control(&shared, &message["params"]);
    }
    if message["method"] == "notifications/client/selection" {
        let changed = shared
            .chrome_control
            .selections
            .lock_or_recover()
            .receive(&message["params"], |id| shared.store.view(id).is_some());
        if changed {
            publish(&shared);
        }
    }
    if message["method"] == "notifications/client/share" {
        let changed = shared
            .chrome_control
            .selections
            .lock_or_recover()
            .receive_share(&message["params"]);
        if changed {
            publish(&shared);
        }
    }
    if message["method"] == "notifications/owner/pairing"
        && let Some(result) = pairing_result(&message["params"])
    {
        super::super::safari::observe(&shared, &message["params"]);
        pairing::observe(&shared, &message["params"], result);
    }
    Ok(())
}

/// The helper's signed pairing state (protocol v6 `notifications/owner/pairing`) in the shape [`update_pairing`]
/// already reads. `waiting` / `paired` carry this Vibe Work's own fingerprint, shown so the person can compare; for
/// `mismatch` the fingerprint is the other identity Chrome holds, so it never replaces ours on screen. An unknown
/// state is ignored (the helper validates and bounds these events; this only informs, it admits nothing).
pub(super) fn pairing_result(params: &Value) -> Option<Value> {
    let fingerprint = params["fingerprint"].clone();
    match params["state"].as_str()? {
        "waiting" => Some(json!({"structuredContent":{
            "error":{"code":"OWNER_APPROVAL_REQUIRED"},"ownerFingerprint":fingerprint}})),
        "paired" => Some(json!({"structuredContent":{
            "error":{"code":"OWNER_CONNECTING"},"ownerFingerprint":fingerprint}})),
        "mismatch" => {
            Some(json!({"structuredContent":{"error":{"code":"OWNER_IDENTITY_MISMATCH"}}}))
        }
        _ => None,
    }
}

pub(in crate::chrome_control) fn update_pairing(shared: &Weak<Shared>, result: &Value) {
    update_pairing_state(shared, result);
    if let Some(shared) = shared.upgrade() {
        shared.chrome_control.owner.starts.connected(&shared);
        super::super::connection_notice::connected(&shared);
    }
}

#[cfg(test)]
#[tokio::test]
async fn action_reply_does_not_rescan_browser_profiles() {
    let core = crate::offline_core::start("action-reply-profile-scan").await;
    super::super::profile_presence::RECONCILES.with(|reads| reads.set(0));
    update_pairing(
        &Arc::downgrade(&core.shared),
        &json!({"structuredContent":{"status":"completed","data":{}}}),
    );
    assert_eq!(
        super::super::profile_presence::RECONCILES.with(std::cell::Cell::get),
        0
    );
    update_pairing(
        &Arc::downgrade(&core.shared),
        &json!({"structuredContent":{"profiles":[],"sessions":[]}}),
    );
    assert_eq!(
        super::super::profile_presence::RECONCILES.with(std::cell::Cell::get),
        1,
        "authenticated inventories still reconcile profile folders"
    );
    core.shutdown().await;
}

fn update_pairing_state(shared: &Weak<Shared>, result: &Value) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    let mut data = result["structuredContent"].clone();
    if !super::super::remove::filter_observation(&shared, &mut data) {
        return;
    }
    super::super::profile_bindings::observe(&shared.chrome_control, &data);
    // Profile folder scans follow authenticated inventories. Ordinary action receipts do not update that inventory.
    if data["profiles"].is_array() {
        super::super::profile_presence::reconcile(&shared);
    }
    shared.chrome_control.owner.wake.observe(&data);
    shared.chrome_control.owner.profile_ids.observe(&data);
    // Keep all browsers' versions before the Chrome-only pairing view below filters them.
    if data["profiles"].is_array() && data.get("profileId").is_none() {
        shared
            .chrome_control
            .owner
            .connected_profiles
            .observe(&data);
        shared.chrome_control.owner.approvals.connected(&data);
    }
    // The pairing states below (Edge's and Chrome's) leave out a profile the person removed, also while its
    // extension still reaches the helper; the observers above keep the helper's own report.
    super::super::profiles::removed_not_connected(&shared.chrome_control, &mut data);
    if cfg!(any(feature = "your-edge", feature = "your-firefox")) {
        super::super::edge_state::update(&shared, &data);
    }
    if data["profileId"]
        .as_str()
        .is_some_and(|id| !super::super::edge_state::chrome_profile(id))
    {
        return;
    }
    if let Some(profiles) = data.get_mut("profiles").and_then(Value::as_array_mut) {
        profiles.retain(|profile| {
            let id = profile["profileId"].as_str();
            if cfg!(any(feature = "your-edge", feature = "your-firefox")) {
                id.is_some_and(super::super::edge_state::chrome_profile)
            } else {
                // Chrome-only helpers historically used unscoped labels; foreign scopes remain foreign.
                id.is_none_or(|id| !id.contains(':') || id.starts_with("chrome:"))
            }
        });
    }
    let data = &data;
    let code = data["error"]["code"].as_str().unwrap_or_default();
    let connected = data["profiles"]
        .as_array()
        .is_some_and(|p| p.iter().any(|p| p["connected"] == true));
    // Only a status answer (its profiles) or the helper's own pairing/owner report says what is connected. An
    // action's failure (a closed tab, an unknown profile, an older extension) says nothing about the connection:
    // taking it as "Not connected" flipped the card for two seconds and replaced the action's own error.
    if data.get("profiles").is_none() && !code.starts_with("OWNER_") {
        return;
    }
    // Every helper status answer names our own fingerprint, with or without a waiting extension: only the helper's
    // waiting report is the pairing step (`addon`), else nothing is connected.
    let waiting = shared
        .chrome_control
        .owner
        .enroll
        .lock_or_recover()
        .waiting_reported();
    let state = PairingState::observe(code, connected, waiting);
    // A status poll has no registered profile while an enabled extension holds another identity.
    // Keep its signed mismatch until a pairing report, live connection or helper reset replaces it.
    if !connected
        && code.is_empty()
        && shared.chrome_control.owner.pairing.lock_or_recover().0 == PairingState::OtherOwner
    {
        return;
    }
    apply_pairing_state(&shared, data, state, connected);
}

fn apply_pairing_state(shared: &Shared, data: &Value, state: PairingState, connected: bool) {
    let mut current = shared.chrome_control.owner.pairing.lock_or_recover();
    // Removal clears this same lock after deleting the registration. A shared status
    // poll may still name the owner's fingerprint, even with no Chrome profiles left.
    if super::super::remove::is_removed(shared, super::super::agent_browser::Browser::Chrome) {
        return;
    }
    if connected {
        shared.chrome_control.mark_paired();
        shared
            .chrome_control
            .owner
            .enroll
            .lock_or_recover()
            .connected();
    }
    let fingerprint = data["ownerFingerprint"]
        .as_str()
        .map(|fingerprint| fingerprint.chars().take(16).collect())
        .or_else(|| current.1.clone());
    let next = (state, fingerprint);
    let changed = *current != next;
    *current = next;
    drop(current);
    publish_setup_if_changed(shared, changed);
}

/// A regular status poll also discovers either browser's extension directory appearing after pairing.
pub(in crate::chrome_control) fn publish_setup_if_changed(shared: &Shared, changed: bool) {
    let view = super::super::commands::view(shared);
    let next = view.clone();
    let mut previous = shared.chrome_control.owner.observed_setup.lock_or_recover();
    if changed || previous.as_ref() != Some(&next) {
        *previous = Some(next);
        drop(previous);
        shared.emit(crate::CoreEvent::ChromeControl { view });
    }
}

#[cfg(test)]
pub(in crate::chrome_control) fn update_work_for_test(shared: &Arc<Shared>, result: &Value) {
    update_work(&Arc::downgrade(shared), result, tokio::time::Instant::now());
}

pub(in crate::chrome_control) fn update_work(
    shared: &Weak<Shared>,
    result: &Value,
    started: tokio::time::Instant,
) {
    let Some(shared) = shared.upgrade() else {
        return;
    };
    let Some(rows) = result["structuredContent"]["sessions"].as_array() else {
        return;
    };
    let data = &result["structuredContent"];
    if result["isError"] == true || data["status"] == "unknown" || data["error"].is_object() {
        return;
    }
    // Gateway opens and person handovers hold this lock through their durable binding update.
    // Defer an older status rather than observing it between `remember` and `work.open`.
    let Ok(_binding) = shared.chrome_control.binding_changes.try_lock() else {
        return;
    };
    let mut tasks = shared.chrome_control.tasks.lock_or_recover();
    let mut work = shared.chrome_control.work.lock_or_recover();
    // A live session the helper reports stopped without Vibe Work asking: the person's Stop in Chrome.
    let stopped = work.stopped_unasked(rows, started);
    let changed = work.observe(rows, &mut tasks, started);
    drop(work);
    drop(tasks);
    // Only the authenticated helper's complete client status can prove that a task has gone away.
    // An action reply or a malformed inventory may contain a partial `sessions` array.
    let complete = data["version"] == 1
        && data["clientId"] == "vibework-owner"
        && data["profiles"].as_array().is_some_and(|profiles| {
            profiles.iter().all(|profile| {
                profile["profileId"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty())
            })
        })
        && rows.iter().all(|row| {
            row["sessionId"].as_str().is_some_and(|id| !id.is_empty())
                && row["profileId"].as_str().is_some_and(|id| !id.is_empty())
                && matches!(
                    row["state"].as_str(),
                    Some(
                        "active"
                            | "connecting"
                            | "idle"
                            | "releasing"
                            | "stopping"
                            | "stopped"
                            | "disconnected"
                    )
                )
        });
    let mut window_closed = Vec::new();
    let mut stop_unconfirmed = Vec::new();
    let released = complete
        && super::super::profile_bindings::reconcile_completed_status(
            &shared.chrome_control,
            rows,
            started,
            &mut window_closed,
            &mut stop_unconfirmed,
        );
    for (chat, profile) in window_closed {
        let browser = Browser::from_profile(&profile);
        let message = if browser == Browser::Firefox {
            "Vibe Work no longer controls this Firefox window.".to_owned()
        } else {
            vw_vocabulary::texts::BROWSER_PROFILE_WINDOW_CLOSED.replace("{browser}", browser.name())
        };
        let _ = shared.store.apply(vw_session::Notification::new(
            "warning",
            json!({"sessionId":chat,"warning":{"code":"browser_window_closed","message":message}}),
        ));
    }
    for (chat, profile) in stop_unconfirmed {
        let browser = Browser::from_profile(&profile);
        let message = format!(
            "{}: close its agent window by hand. Stop unconfirmed; try another browser.",
            browser.name()
        );
        let _ = shared.store.apply(vw_session::Notification::new(
            "warning",
            json!({"sessionId":chat,"warning":{"code":"browser_stop_unconfirmed","message":message}}),
        ));
    }
    super::super::person_stop::received(&shared, &stopped);
    super::super::frames::observe(&shared, rows);
    if changed || released {
        publish(&shared);
    }
}

#[cfg(all(test, feature = "your-firefox", feature = "your-edge"))]
mod tests {
    use super::*;
    use crate::chrome_control::{agent_firefox_close_tests, profile_bindings, test_support};

    #[tokio::test]
    async fn firefox_control_loss_notice_does_not_claim_the_native_window_closed() {
        let (core, _) = agent_firefox_close_tests::fixture("firefox-control-loss-notice").await;
        let chrome = &core.shared.chrome_control;
        let profile = "firefox:agent";
        profile_bindings::remember(chrome, "s", profile, Some("controlled-tab"))
            .expect("Firefox binding");
        chrome
            .work
            .lock_or_recover()
            .open("controlled-tab", "s", "active", profile, None);
        test_support::chat(&core.shared, "other");
        profile_bindings::remember(chrome, "other", "chrome:personal", None)
            .expect("other chat binding");
        let mut events = core.subscribe(None);
        let disconnected = json!({"structuredContent":{
            "version":1,"clientId":"vibework-owner","profiles":[],"sessions":[{
                "sessionId":"controlled-tab","clientSessionId":"s","profileId":profile,
                "state":"disconnected","capture":"unknown","suspensionReason":"WINDOW_CLOSED",
                "target":null,"windowId":7,"scope":"window"
            }]
        }});
        for _ in 0..2 {
            update_work_for_test(&core.shared, &disconnected);
        }
        let mut notices = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(std::time::Duration::from_millis(300), events.next()).await
        {
            let value = serde_json::to_value(event).expect("serialize event");
            let params = &value["change"]["params"];
            if params["warning"]["code"] == "browser_window_closed" {
                notices.push(params.clone());
            }
        }
        assert_eq!(notices.len(), 1, "one notice for the retired control lease");
        assert_eq!(notices[0]["sessionId"], "s");
        assert_eq!(profile_bindings::selected(chrome, "s"), None);
        assert_eq!(
            profile_bindings::selected(chrome, "other").as_deref(),
            Some("chrome:personal")
        );
        assert_eq!(
            notices[0]["warning"]["message"],
            "Vibe Work no longer controls this Firefox window."
        );
        core.shutdown().await;
    }
}
