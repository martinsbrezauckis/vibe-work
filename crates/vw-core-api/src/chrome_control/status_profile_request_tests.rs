//! `chrome_status` advertises the actions of the profile the agent asked about, not of the chat's selected profile.
use super::annotate_modes;
use serde_json::{Value, json};

fn status() -> Value {
    let profile = |id: &str, features: Value| {
        json!({"profileId":id,"connected":true,"extensionVersion":"1.0.0",
            "features":features,"extensionCapabilities":features})
    };
    json!({"structuredContent":{
        "profiles":[profile("safari:p", json!(["page.find"])), profile("chrome:p", json!([]))],
        "capabilities":{"actions":[{"action":"page.find"}]}
    }})
}

async fn listed(requested: Value) -> bool {
    let fixture = crate::feature_test_core::Fixture::new().await;
    let shared = &fixture.core.shared;
    // The chat is bound to Chrome; Safari is connected but not selected for it.
    shared
        .chrome_control
        .chat_profiles
        .lock()
        .unwrap()
        .insert("s".into(), "chrome:p".into());
    let mut reply = status();
    annotate_modes(shared, "s", "chrome_status", &requested, &mut reply);
    let found = reply["structuredContent"]["capabilities"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["action"] == "page.find");
    fixture.finish().await;
    found
}

#[tokio::test]
async fn a_connected_but_unselected_profile_lists_its_own_actions() {
    assert!(listed(json!({"profileId":"safari:p"})).await);
}

#[tokio::test]
async fn a_bare_browser_name_means_that_browsers_connected_profile() {
    assert!(listed(json!({"profileId":"safari"})).await);
}

#[tokio::test]
async fn an_unknown_or_unsupporting_profile_lists_no_foreign_actions() {
    assert!(!listed(json!({"profileId":"safari:other"})).await);
    assert!(!listed(json!({"profileId":"chrome:p"})).await);
}

#[tokio::test]
async fn without_a_requested_profile_the_chats_selection_still_decides() {
    assert!(!listed(Value::Null).await);
    assert!(!listed(json!({})).await);
}
