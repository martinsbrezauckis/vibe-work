//! Chrome and Edge sign-in targets below Full access. The browser extension is published on its own schedule, and an
//! extension without `login.targets.v1` accepts card-number, PIN and security-code fields as sign-in targets: a saved
//! user name or password could reach them. The extension classifies the target in the page itself, so the app has no
//! other view of the field; a chat below Full access therefore signs in on Chrome or Edge only through an extension
//! that reports the capability. The capability means: the extension refuses sign-in targets it recognises as a card
//! number, PIN or card security code, and one-time-code boxes it recognises (English and German wording, autocomplete
//! one-time-code). It is a recogniser: a field it does not recognise is not refused.
//! Full access, Firefox and Safari (shipped with the app), and HTTP sign-in (no page field) are unchanged.
//! Called by `login::prepare_with_grant` before anything is sent to the helper.
use super::{agent_browser::Browser, owner};
use crate::ask::tool_calls::receipts::Execution;
use crate::core::Shared;
use serde_json::{Value, json};
use vw_ask::chrome::Tier;

/// The extension capability that says its sign-in check refuses card, PIN, security-code and one-time-code fields.
pub(super) const CAPABILITY: &str = "login.targets.v1";

/// The finished refusal to give instead of a sign-in preflight, or `None` when the preflight may be sent: the call is
/// not a page-field sign-in on Chrome or Edge below Full access, or the connected extension reports the capability.
/// When the extension cannot be read the answer is the refusal (no field is aimed at an extension that cannot vouch
/// for it). The same result shape as any other answer that needs no vault step.
pub(super) async fn refused(
    shared: &Shared,
    browser: Browser,
    authority: Tier,
    args: &Value,
) -> Option<Execution> {
    let answer = refusal(shared, browser, authority, args).await?;
    let mut answer = super::content::for_model(answer);
    super::output::guard(&mut answer);
    Some(Box::pin(std::future::ready(Ok(
        json!({"vwMcpResult":answer}),
    ))))
}

async fn refusal(
    shared: &Shared,
    browser: Browser,
    authority: Tier,
    args: &Value,
) -> Option<owner::Answer> {
    if !matches!(browser, Browser::Chrome | Browser::Edge)
        || authority == Tier::FullAccess
        || args["action"] != "auth.fill"
        || reports(shared, args).await
    {
        return None;
    }
    // While the new extension is not published (the signed manifest says so) there is nothing to update yet.
    let text = if super::commands::store_review(shared) {
        super::content::extension_update_pending(browser.short_name())
    } else {
        super::content::extension_update(browser.short_name())
    };
    Some(owner::own(&text, "EXTENSION_UPDATE_REQUIRED"))
}

/// Whether the extension of this call's browser session is connected and reports the capability, by the helper's live
/// status (the same read as `private_capture`).
async fn reports(shared: &Shared, args: &Value) -> bool {
    let Some(session) = args["sessionId"].as_str() else {
        return false;
    };
    let status = shared
        .chrome_control
        .owner
        .call("chrome_status", json!({}))
        .await;
    let body = &status.value()["structuredContent"];
    let profile = body["sessions"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["sessionId"] == session))
        .and_then(|row| row["profileId"].as_str());
    profile.is_some_and(|profile| {
        body["profiles"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["profileId"] == profile
                    && row["connected"] == true
                    && row["extensionCapabilities"]
                        .as_array()
                        .is_some_and(|caps| caps.contains(&json!(CAPABILITY)))
            })
        })
    })
}
