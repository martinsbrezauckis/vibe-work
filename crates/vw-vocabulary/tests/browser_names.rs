//! The agent-facing browser texts name the app's browser as Settings does: the Vibe Work browser, never "built-in
//! browser". Depends on the generated vocabulary lookups; called by Cargo's focused vocabulary tests.

#[test]
fn browser_waiting_and_profile_texts_say_vibe_work_browser() {
    for id in [
        "browserWaitingReceipt",
        "browserWaitingFinishedReceipt",
        "browserWaitingChatFull",
        "browserWaitingAppFull",
        "browserProfileAgentRefusal",
        "browserProfileAgentSelection",
    ] {
        let text = vw_vocabulary::text(id).unwrap();
        assert!(text.contains("Vibe Work browser"), "{id}: {text}");
        assert!(
            !text.to_lowercase().contains("built-in browser"),
            "{id}: {text}"
        );
    }
}
