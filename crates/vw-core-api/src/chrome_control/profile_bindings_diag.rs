//! The open-answer decision as one support log record (see `gateway_steps::confirm_open_answer`): enum-like names and
//! booleans only.
use super::{ChromeControl, known_own_session, own_cancel_pending};
use serde_json::Value;
use vw_platform::sync::LockRecover;

/// What the open-answer decision looked at, for the support log only: enum-like names and booleans, never a URL, title,
/// page text, profile name or id; the session id appears only as a short hash.
#[allow(
    clippy::struct_excessive_bools,
    reason = "a flat record of independent checks for one log line"
)]
pub(in crate::chrome_control) struct OpenDiagnosis {
    pub(in crate::chrome_control) code: String,
    pub(in crate::chrome_control) state: String,
    pub(in crate::chrome_control) reason: String,
    pub(in crate::chrome_control) last_confirmed: bool,
    pub(in crate::chrome_control) client_is_chat: bool,
    pub(in crate::chrome_control) id_in_identity: bool,
    pub(in crate::chrome_control) profile_match: bool,
    pub(in crate::chrome_control) own_cancel_pending: bool,
    pub(in crate::chrome_control) known_own_session: bool,
    pub(in crate::chrome_control) id_hash: String,
}

fn enum_name(value: &Value) -> String {
    value
        .as_str()
        .filter(|text| {
            text.len() <= 40 && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        .unwrap_or("-")
        .to_owned()
}

pub(in crate::chrome_control) fn diagnose_open_answer(
    chrome: &ChromeControl,
    chat: &str,
    requested: Option<&str>,
    answer: &Value,
) -> OpenDiagnosis {
    use std::hash::{Hash, Hasher};
    let error = &answer["structuredContent"]["error"];
    let row = &error["details"]["session"];
    let held = row["sessionId"].as_str().and_then(|id| {
        chrome
            .bindings
            .lock_or_recover()
            .sessions
            .get(id)
            .filter(|held| held.chat.as_deref() == Some(chat))
            .map(|held| held.profile.clone())
    });
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    row["sessionId"]
        .as_str()
        .unwrap_or_default()
        .hash(&mut hasher);
    OpenDiagnosis {
        code: enum_name(&error["code"]),
        state: enum_name(&row["state"]),
        reason: enum_name(&row["suspensionReason"]),
        last_confirmed: row["lastConfirmed"].is_object(),
        client_is_chat: row["clientSessionId"] == chat,
        id_in_identity: held.is_some(),
        profile_match: held
            .zip(row["profileId"].as_str())
            .is_some_and(|(held, row_profile)| {
                crate::chrome_control::profile_ids::same(&held, row_profile)
            }),
        own_cancel_pending: own_cancel_pending(chrome, chat, requested, answer),
        known_own_session: known_own_session(chrome, chat, answer),
        id_hash: format!("{:08x}", hasher.finish() & 0xffff_ffff),
    }
}

/// Whether the saved fence for `chat` is keyed on a session this chat's identity record holds ("own") or another/no id.
pub(in crate::chrome_control) fn fence_key_kind(
    chrome: &ChromeControl,
    chat: &str,
) -> &'static str {
    let saved = chrome.bindings.lock_or_recover();
    match saved.uncertain_opens.get(chat) {
        None => "none",
        Some(open) => match open.id.as_deref().and_then(|id| saved.sessions.get(id)) {
            Some(held) if held.chat.as_deref() == Some(chat) => "own_live_session",
            Some(_) => "other_chat_session",
            None => "unknown_or_no_id",
        },
    }
}
