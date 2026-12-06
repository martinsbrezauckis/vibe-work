use super::*;
#[test]
fn a_missing_browser_credential_says_connect_not_ready() {
    for state in [PairingState::WindowClosed, PairingState::Unknown] {
        let view = state_view(state, true, true, true);
        assert_eq!(view.state, super::super::AddonState::OwnerCredentialMissing);
        assert_ne!(view.label, "Ready");
        assert_eq!(view.action, Some(super::super::addon::AddonAction::Connect));
        assert!(view.instruction.contains("Connect"), "{}", view.instruction);
        assert!(!view.instruction.contains("automatically"));
    }
    // A live window or an absent Firefox keeps its own, more specific facts.
    assert_eq!(
        state_view(PairingState::WindowOpen, true, true, true).state,
        super::super::AddonState::Connected
    );
    assert_eq!(
        state_view(PairingState::NotInstalled, true, true, true).state,
        super::super::AddonState::ChromeMissing
    );
}

/// A fresh or upgraded profile has no browser credential and has never started the helper: the settings read and
/// the agent's status must both learn that from the key service, then show Connect instead of Ready.
#[tokio::test]
async fn fresh_profile_without_a_credential_is_not_ready_in_settings_or_status() {
    let name = "firefox-fresh-no-credential";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = super::super::owner_credential_tests::memory_keys(&root).await;
    let core = crate::offline_core::start_with(name, |config, dir| {
        config.keys = Some(keys.clone());
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        config.chrome_control.package = Some(package);
    })
    .await;
    super::super::test_support::chat(&core.shared, "s");
    *core
        .shared
        .chrome_control
        .owner
        .firefox_pairing
        .lock()
        .unwrap() = (PairingState::WindowClosed, None);
    assert_eq!(
        addon(&core.shared).label,
        "Ready",
        "nothing has asked the key service yet"
    );
    super::super::owner::probe_credential(&core.shared).await;
    let shown = addon(&core.shared);
    assert_eq!(shown.label, "Connect needed");
    assert_eq!(
        shown.action,
        Some(super::super::addon::AddonAction::Connect)
    );
    let setup = setup_view(&core.shared).unwrap();
    assert_ne!(setup.pairing_state, PairingState::WindowClosed);
    // The person's Connect creates the credential; the next read shows Ready again.
    keys.create_chrome_owner().await.unwrap();
    super::super::owner::probe_credential(&core.shared).await;
    assert_eq!(addon(&core.shared).label, "Ready");
    // The agent's status probes by itself, so it never reports Ready first.
    keys.delete_chrome_owner().await.unwrap();
    super::super::test_support::answering(&core.shared, |_, _| {
        super::super::output_tests::mcp(json!({"firefoxWindow":"Window closed"}))
    });
    let answer = super::super::gateway::call(
        &core.shared,
        "s",
        "chrome_status",
        json!({"profileId":"firefox:agent"}),
    )
    .await
    .unwrap();
    let text = answer.to_string();
    assert!(
        text.contains("Connect needed") || text.contains("credential is missing"),
        "{text}"
    );
    assert!(!text.contains("automatically"), "{text}");
    core.shutdown().await;
}

#[tokio::test]
async fn a_refused_open_for_a_missing_credential_is_remembered() {
    let name = "firefox-open-missing-credential";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = super::super::owner_credential_tests::memory_keys(&root).await;
    let core = crate::offline_core::start_with(name, |config, dir| {
        config.keys = Some(keys);
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        config.chrome_control.package = Some(package);
    })
    .await;
    let error = window(&core.shared, true).await.unwrap_err();
    assert!(
        error.to_string().contains("credential is missing"),
        "{error}"
    );
    assert!(
        core.shared
            .chrome_control
            .owner
            .credential_missing
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    // The read below depends on Firefox being installed, which a clean machine does not have: fix the pairing
    // state the way the sibling test does, so only the remembered refusal decides the label.
    *core
        .shared
        .chrome_control
        .owner
        .firefox_pairing
        .lock()
        .unwrap() = (PairingState::WindowClosed, None);
    assert_eq!(addon(&core.shared).label, "Connect needed");
    core.shutdown().await;
}
