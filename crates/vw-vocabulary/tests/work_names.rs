//! Checks that core dialogs can use the same project and session names as the UI.
//! Depends on the generated vocabulary lookups; called by Cargo's focused vocabulary tests.

#[test]
fn project_and_session_names_are_shared() {
    for (id, name) in [
        ("projectTab", "Project"),
        ("handbook", "handbook"),
        ("page", "page"),
        ("session", "Chat"),
    ] {
        assert_eq!(
            vw_vocabulary::term("workNames", id).map(|term| term.name),
            Some(name)
        );
    }
    assert_eq!(vw_vocabulary::text("newChat"), Some("New chat"));
}

#[test]
fn identical_copy_keeps_both_lookup_keys() {
    for id in ["accessDefaultDescription", "defaultThinkingDescription"] {
        assert_eq!(vw_vocabulary::text(id), Some("Applies to new chats."));
    }
}

#[test]
fn removed_plan_access_is_not_offered_by_the_vocabulary() {
    assert!(vw_vocabulary::term("accessModes", "vw-plan").is_none());
    assert!(
        !vw_vocabulary::term("accessModes", "plan")
            .unwrap()
            .description
            .contains("Plan on a page")
    );
}

#[test]
fn offline_start_gives_one_restart_sentence() {
    assert_eq!(
        vw_vocabulary::text("offlineStartRestart"),
        Some(
            "If Vibe Work could not reach the provider when it started, restart Vibe Work once the connection is back."
        )
    );
}

#[test]
fn unfetched_model_list_refusal_keeps_the_exact_conditional_action() {
    assert_eq!(
        vw_vocabulary::text("offlineModelListRefusal"),
        Some(
            "The saved model for this chat cannot be checked because Vibe Work has no model list from Mistral yet. If Vibe Work could not reach Mistral when it started, check the network or proxy settings and restart Vibe Work once the connection is back."
        )
    );
}
