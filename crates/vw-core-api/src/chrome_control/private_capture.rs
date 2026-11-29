//! Owner-only page-to-vault capture. The private value never enters a `chrome_execute` receipt, agent output cache,
//! helper diagnostic, Debug response or model tool answer. The helper checks the retained ref and document itself.
use std::sync::Arc;

use serde_json::{Value, json};
use vw_platform::sync::LockRecover;
use zeroize::Zeroizing;

use crate::core::Shared;

use super::Browser;

const NO_V2: &str = "Not run: this browser helper does not support private vault capture. Update the Chrome or Edge extension and helper, then read the page again.";
const EXTENSION_UPDATE: &str = "The Chrome or Edge browser extension must be updated first to save this page's value to the vault.";
const FAILED: &str = "The private browser capture was refused or changed; read the page again and use its current ref.";

pub(crate) struct Captured {
    pub(crate) value: Zeroizing<String>,
    pub(crate) origin: String,
}

/// Rechecks the app's chat, mode, owned helper session, browser profile and Stop state. The helper repeats its
/// own stronger tab/document/ref checks around the field read and before returning the one-use private value.
pub(crate) fn current(
    shared: &Shared,
    chat: &str,
    session: &str,
    browser: Browser,
) -> Result<String, String> {
    if !matches!(browser, Browser::Chrome | Browser::Edge) || shared.store.view(chat).is_none() {
        return Err(FAILED.into());
    }
    let request = json!({"sessionId":session,"action":"page.read","args":{}});
    super::gateway::validate_session(shared, chat, "chrome_execute", &request)?;
    let work = shared.chrome_control.work.lock_or_recover();
    let profile = work.profile_of(session).ok_or(FAILED)?.to_owned();
    if !matches!(work.state_of(session, chat), Some("active" | "idle"))
        || Browser::from_profile(&profile) != browser
    {
        return Err(FAILED.into());
    }
    drop(work);
    super::reconnect::stopped(shared, chat, browser)?;
    super::check::authorize_read(shared, chat, "chrome_execute", &request, None)?;
    Ok(profile)
}

/// Reads one protected value over the authenticated private owner RPC. An older v1 helper is refused before it
/// sees a capture request. No helper-supplied error text is returned to a chat or a log.
pub(crate) async fn capture(
    shared: &Arc<Shared>,
    chat: &str,
    session: &str,
    tab: u64,
    reference: &str,
    browser: Browser,
) -> Result<Captured, String> {
    if tab == 0
        || i32::try_from(tab).is_err()
        || reference.is_empty()
        || reference.len() > 100
        || session.is_empty()
    {
        return Err("The browser session, tab or ref is invalid; read the page again.".into());
    }
    let profile = current(shared, chat, session, browser)?;
    let operation = shared.chrome_control.external_video.operation(session);
    let _operation_guard = operation.lock().await;
    let status = shared
        .chrome_control
        .owner
        .call("chrome_status", json!({}))
        .await;
    let body = &status.value()["structuredContent"];
    let status_profile = body["sessions"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["sessionId"] == session))
        .and_then(|row| row["profileId"].as_str())
        .ok_or(NO_V2)?;
    if !super::profile_ids::same(status_profile, &profile) {
        return Err(NO_V2.into());
    }
    let row = body["profiles"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["profileId"] == profile && row["connected"] == true)
        })
        .ok_or(NO_V2)?;
    if !row["extensionCapabilities"]
        .as_array()
        .is_some_and(|caps| caps.contains(&json!("vault.capture.v2")))
    {
        return Err(EXTENSION_UPDATE.into());
    }
    if !row["helperCapabilities"]
        .as_array()
        .is_some_and(|caps| caps.contains(&json!("vault.capture.v2")))
    {
        return Err(NO_V2.into());
    }
    current(shared, chat, session, browser)?;
    let mut result = shared
        .chrome_control
        .owner
        .rpc_result(
            "owner.captureSecret",
            json!({"sessionId":session,"action":"secret.capture","args":{"tabId":tab,"ref":reference}}),
        )
        .await
        .map_err(|_| FAILED.to_owned())?;
    // Move the string out before any later validation can fail. Dropping this buffer zeros it; the owner pipe
    // moves the JSON result instead of cloning it. No result object is projected into a tool receipt.
    let value = match result.pointer_mut("/data/privateValue").map(Value::take) {
        Some(Value::String(value)) => Zeroizing::new(value),
        _ => return Err(FAILED.into()),
    };
    current(shared, chat, session, browser)?;
    if result["status"] != "completed" || value.is_empty() || value.len() > 4096 {
        return Err(FAILED.into());
    }
    let origin = result["data"]["origin"].as_str().ok_or(FAILED)?;
    let parsed = url::Url::parse(origin).map_err(|_| FAILED)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.origin().ascii_serialization() != origin
        || origin.contains(value.as_str())
        || !result["data"]["documentId"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 256)
    {
        return Err(FAILED.into());
    }
    Ok(Captured {
        value,
        origin: origin.to_owned(),
    })
}
