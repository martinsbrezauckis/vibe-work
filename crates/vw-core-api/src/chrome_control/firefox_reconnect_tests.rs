//! Firefox registration ownership, Ready consistency and Reconnect behavior.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test fixtures and setup assertions panic on failure"
)]
use super::*;
use crate::Origin;
use serde_json::json;

fn package_dir(dir: &std::path::Path) -> std::path::PathBuf {
    let package = dir.join("package");
    std::fs::create_dir_all(package.join("bin")).unwrap();
    std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
    package
}

async fn core_with_keys(name: &str) -> (crate::Core, std::sync::Arc<vw_keys::KeyService>) {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = super::super::owner_credential_tests::memory_keys(&root).await;
    keys.create_chrome_owner().await.unwrap();
    let keys_clone = keys.clone();
    let core = crate::offline_core::start_with(name, move |config, dir| {
        config.keys = Some(keys_clone);
        config.chrome_control.package = Some(package_dir(dir));
        config.chrome_control.firefox_launcher = Some(std::sync::Arc::new(|_| Ok(())));
    })
    .await;
    super::super::test_support::chat(&core.shared, "s");
    core.shared
        .chrome_control
        .owner
        .answering(|_, _| json!({"applied":true}));
    (core, keys)
}

#[tokio::test]
async fn live_foreign_firefox_registration_is_not_ready_and_refuses_open() {
    let (core, _) = core_with_keys("firefox-foreign-live").await;
    let home = core.shared.chrome_control.config.user_home.clone().unwrap();
    if cfg!(unix) {
        let other_helper = home.join("other/bin").join(setup::helper_name());
        std::fs::create_dir_all(other_helper.parent().unwrap()).unwrap();
        std::fs::write(&other_helper, b"other-helper").unwrap();
        let hosts = home.join(".mozilla/native-messaging-hosts");
        std::fs::create_dir_all(&hosts).unwrap();
        std::fs::write(
            hosts.join(format!("{}.json", setup::HOST_NAME)),
            serde_json::to_vec(&json!({
                "name": setup::HOST_NAME,
                "path": other_helper,
                "type": "stdio",
                "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
            }))
            .unwrap(),
        )
        .unwrap();
    } else {
        #[cfg(windows)]
        {
            let other_helper = home.join("other/bin").join(setup::helper_name());
            std::fs::create_dir_all(other_helper.parent().unwrap()).unwrap();
            std::fs::write(&other_helper, b"other-helper").unwrap();
            let other_manifest = home.join("other/host.json");
            std::fs::write(
                &other_manifest,
                serde_json::to_vec(&json!({
                    "name": setup::HOST_NAME,
                    "path": other_helper,
                    "type": "stdio",
                    "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
                }))
                .unwrap(),
            )
            .unwrap();
            let key = format!(
                r"{}\{}",
                core.shared.chrome_control.config.firefox_registry_root,
                setup::HOST_NAME
            );
            assert!(
                std::process::Command::new("reg")
                    .args([
                        "add",
                        &key,
                        "/ve",
                        "/d",
                        other_manifest.to_str().unwrap(),
                        "/f",
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    let offer = core.firefox_setup_offer().unwrap();
    let error = core
        .firefox_setup(Origin::Ui, offer.offer_id)
        .await
        .unwrap_err();
    assert!(
        error
            .message
            .contains("Firefox is connected to another Vibe Work setup"),
        "{error}"
    );
    let view = setup_view(&core.shared).unwrap();
    assert_ne!(view.pairing, "Ready");
    assert_ne!(view.pairing_state, PairingState::WindowClosed);
    let card = view.addon.unwrap();
    assert_ne!(card.label, "Ready");
    assert_ne!(
        card.action,
        Some(super::super::addon::AddonAction::Reconnect)
    );

    let open = super::super::gateway::call(
        &core.shared,
        "s",
        "chrome_session",
        json!({"action":"open","profileId":"firefox:agent"}),
    )
    .await
    .unwrap();
    assert_eq!(
        open["vwMcpResult"]["structuredContent"]["error"]["code"],
        "OWNER_REQUIRED"
    );
    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn earlier_firefox_registration_offers_reconnect_and_refuses_debug_api() {
    let (core, _) = core_with_keys("firefox-earlier-offered").await;
    // Simulate an earlier installation having left our helper and offered Reconnect on Firefox.
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    let helper = state.join("bin").join(setup::helper_name());
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    std::fs::write(&helper, b"helper").unwrap();
    let earlier = state.parent().unwrap().join("earlier-firefox/host.json");
    std::fs::create_dir_all(earlier.parent().unwrap()).unwrap();
    std::fs::write(
        &earlier,
        serde_json::to_vec(&json!({
            "name": setup::HOST_NAME,
            "path": helper,
            "type": "stdio",
            "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
        }))
        .unwrap(),
    )
    .unwrap();
    let key = format!(
        r"{}\{}",
        chrome.config.firefox_registry_root,
        setup::HOST_NAME
    );
    assert!(
        std::process::Command::new("reg")
            .args(["add", &key, "/ve", "/d", earlier.to_str().unwrap(), "/f"])
            .status()
            .unwrap()
            .success()
    );
    // Click 1 (Connect): refuses without replacing and offers Reconnect.
    let offer = core.firefox_setup_offer().unwrap();
    let err = core
        .firefox_setup(Origin::Ui, offer.offer_id)
        .await
        .unwrap_err();
    assert_eq!(
        err.message,
        "Firefox is still linked to an earlier Vibe Work installation."
    );
    let view = setup_view(&core.shared).unwrap();
    assert_eq!(view.pairing_state, PairingState::OtherOwner);
    assert_eq!(
        view.pairing,
        "Firefox is still linked to an earlier Vibe Work installation."
    );
    let card = view.addon.unwrap();
    assert_eq!(card.state, super::super::AddonState::OtherOwner);
    assert_eq!(
        card.action,
        Some(super::super::addon::AddonAction::Reconnect)
    );

    // DebugApi cannot trigger the person-pressed Reconnect.
    let debug_offer = core.firefox_setup_offer().unwrap();
    let debug_err = core
        .firefox_setup(Origin::DebugApi, debug_offer.offer_id)
        .await
        .unwrap_err();
    assert_eq!(
        debug_err.message,
        "Firefox is still linked to an earlier Vibe Work installation."
    );

    // Person's Reconnect (Origin::Ui) replaces it and returns the one-time notice.
    let reconnect_offer = core.firefox_setup_offer().unwrap();
    let done = core
        .firefox_setup(Origin::Ui, reconnect_offer.offer_id)
        .await
        .unwrap();
    let CommandResult::ChromeControl {
        hint: Some(hint), ..
    } = done
    else {
        panic!("expected one-time setup notice: {done:?}");
    };
    assert!(hint.contains("old Firefox connection"), "{hint}");
    assert_ne!(
        setup_view(&core.shared).unwrap().pairing_state,
        PairingState::OtherOwner
    );
    core.shutdown().await;
}

async fn core_for_os(label: &str, macos: bool) -> crate::Core {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{label}-{}", std::process::id()));
    let keys = super::super::owner_credential_tests::memory_keys(&root).await;
    keys.create_chrome_owner().await.unwrap();
    let core = crate::offline_core::start_with(label, move |config, dir| {
        config.keys = Some(keys);
        config.chrome_control.package = Some(package_dir(dir));
        config.chrome_control.firefox_launcher = Some(std::sync::Arc::new(|_| Ok(())));
        config.chrome_control.macos = Some(macos);
    })
    .await;
    if macos {
        let home = core
            .shared
            .chrome_control
            .config
            .user_home
            .as_ref()
            .unwrap();
        std::fs::create_dir_all(home.join("Library/Application Support")).unwrap();
        let exe = home.join("Applications/Firefox.app/Contents/MacOS/firefox");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"browser").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }
    super::super::test_support::chat(&core.shared, "s");
    core.shared
        .chrome_control
        .owner
        .answering(|_, _| json!({"applied":true}));
    core
}

#[cfg(not(windows))]
#[tokio::test]
async fn macos_and_linux_real_path_foreign_registration_is_not_ready_and_stays_refused() {
    for macos in [false, true] {
        let label = if macos {
            "firefox-foreign-macos"
        } else {
            "firefox-foreign-linux"
        };
        let core = core_for_os(label, macos).await;
        let home = core.shared.chrome_control.config.user_home.clone().unwrap();
        let other_helper = home.join("other/bin").join(setup::helper_name());
        std::fs::create_dir_all(other_helper.parent().unwrap()).unwrap();
        std::fs::write(&other_helper, b"other-helper").unwrap();
        let hosts = if macos {
            home.join("Library/Application Support/Mozilla/NativeMessagingHosts")
        } else {
            home.join(".mozilla/native-messaging-hosts")
        };
        std::fs::create_dir_all(&hosts).unwrap();
        let manifest_path = hosts.join(format!("{}.json", setup::HOST_NAME));
        let manifest_bytes = serde_json::to_vec(&json!({
            "name": setup::HOST_NAME,
            "path": other_helper,
            "type": "stdio",
            "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
        }))
        .unwrap();
        std::fs::write(&manifest_path, &manifest_bytes).unwrap();

        let view = setup_view(&core.shared).unwrap();
        assert_ne!(view.pairing, "Ready", "macos {macos}: must not say Ready");
        assert_ne!(view.pairing_state, PairingState::WindowClosed);
        assert_ne!(view.pairing_state, PairingState::OtherOwner);
        let card = view.addon.unwrap();
        assert_eq!(card.label, "Not connected", "macos {macos}");
        assert_eq!(card.action, None, "macos {macos}: no Reconnect swap button");
        assert!(
            card.instruction
                .contains("Firefox is connected to another Vibe Work setup"),
            "macos {macos}: {}",
            card.instruction
        );

        for (tool, args) in [
            ("chrome_status", json!({"profileId":"firefox:agent"})),
            (
                "chrome_session",
                json!({"action":"open","profileId":"firefox:agent"}),
            ),
        ] {
            let reply = super::super::gateway::call(&core.shared, "s", tool, args)
                .await
                .unwrap();
            assert_eq!(
                reply["vwMcpResult"]["structuredContent"]["error"]["code"],
                "OWNER_REQUIRED"
            );
        }

        let offer = core.firefox_setup_offer().unwrap();
        let err = core
            .firefox_setup(Origin::Ui, offer.offer_id)
            .await
            .unwrap_err();
        assert!(
            err.message
                .contains("Firefox is connected to another Vibe Work setup"),
            "macos {macos}: {err}"
        );
        assert_eq!(std::fs::read(&manifest_path).unwrap(), manifest_bytes);
        core.shutdown().await;
    }
}

#[tokio::test]
async fn status_read_and_addons_click_keep_changed_allowed_extensions_unchanged() {
    let modes: &[bool] = if cfg!(windows) {
        &[false]
    } else {
        &[false, true]
    };
    for &macos in modes {
        let label = if macos {
            "firefox-changed-ext-macos"
        } else {
            "firefox-changed-ext-linux"
        };
        let core = core_for_os(label, macos).await;
        let chrome = &core.shared.chrome_control;
        let state = chrome.dir().unwrap();
        let home = chrome.config.user_home.clone().unwrap();
        setup::install_for(
            &chrome.config,
            state,
            &core.shared.instructions.own_home,
            "Mozilla Firefox",
        )
        .unwrap();
        let manifest_path = if cfg!(windows) {
            state
                .join("firefox-host")
                .join(format!("{}.json", setup::HOST_NAME))
        } else if macos {
            home.join("Library/Application Support/Mozilla/NativeMessagingHosts")
                .join(format!("{}.json", setup::HOST_NAME))
        } else {
            home.join(".mozilla/native-messaging-hosts")
                .join(format!("{}.json", setup::HOST_NAME))
        };
        let helper = state.join("bin").join(setup::helper_name());
        let foreign_ext = serde_json::to_vec(&json!({
            "name": setup::HOST_NAME,
            "path": helper,
            "type": "stdio",
            "allowed_extensions": ["other-extension@example.com"]
        }))
        .unwrap();
        std::fs::write(&manifest_path, &foreign_ext).unwrap();

        let CommandResult::ChromeControl { view, .. } = core
            .chrome_control(
                Origin::Ui,
                crate::chrome_control::ChromeControlRequest::Read {},
            )
            .await
            .unwrap()
        else {
            panic!("expected ChromeControl result");
        };
        let ff = view.firefox.unwrap();
        assert_ne!(ff.pairing, "Ready", "macos {macos}");
        assert_ne!(
            ff.pairing_state,
            PairingState::WindowClosed,
            "macos {macos}"
        );
        assert!(ff.addon.unwrap().action.is_some(), "macos {macos}");
        assert_eq!(std::fs::read(&manifest_path).unwrap(), foreign_ext);

        for (origin, req) in [
            (
                Origin::Ui,
                crate::chrome_control::ChromeControlRequest::OpenFirefoxStore {},
            ),
            (
                Origin::DebugApi,
                crate::chrome_control::ChromeControlRequest::ReconnectFirefox {},
            ),
        ] {
            assert!(core.chrome_control(origin, req).await.is_err());
            assert_eq!(std::fs::read(&manifest_path).unwrap(), foreign_ext);
        }

        core.chrome_control(
            Origin::Ui,
            crate::chrome_control::ChromeControlRequest::ReconnectFirefox {},
        )
        .await
        .unwrap();
        let restored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            restored["allowed_extensions"],
            json!([setup::FIREFOX_EXTENSION_ID]),
            "macos {macos}"
        );
        assert_ne!(
            setup_view(&core.shared).unwrap().pairing_state,
            PairingState::Disconnected
        );
        core.shutdown().await;
    }
}

#[tokio::test]
async fn refused_firefox_setup_with_existing_receipt_rolls_back_created_credential() {
    let (core, keys) = core_with_keys("firefox-refused-credential-rollback").await;
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    // Simulate an existing setup.json receipt while the browser owner credential is missing.
    std::fs::create_dir_all(state).unwrap();
    std::fs::write(state.join("setup.json"), b"{}").unwrap();
    keys.delete_chrome_owner().await.unwrap();
    chrome
        .owner
        .credential_missing
        .store(true, std::sync::atomic::Ordering::SeqCst);

    // Put a live foreign Firefox registration so install_for refuses.
    let home = chrome.config.user_home.clone().unwrap();
    let other_helper = home.join("other/bin").join(setup::helper_name());
    std::fs::create_dir_all(other_helper.parent().unwrap()).unwrap();
    std::fs::write(&other_helper, b"other-helper").unwrap();
    if cfg!(unix) {
        let hosts = home.join(".mozilla/native-messaging-hosts");
        std::fs::create_dir_all(&hosts).unwrap();
        std::fs::write(
            hosts.join(format!("{}.json", setup::HOST_NAME)),
            serde_json::to_vec(&json!({
                "name": setup::HOST_NAME,
                "path": other_helper,
                "type": "stdio",
                "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
            }))
            .unwrap(),
        )
        .unwrap();
    } else {
        #[cfg(windows)]
        {
            let other_manifest = home.join("other/host.json");
            std::fs::write(
                &other_manifest,
                serde_json::to_vec(&json!({
                    "name": setup::HOST_NAME,
                    "path": other_helper,
                    "type": "stdio",
                    "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
                }))
                .unwrap(),
            )
            .unwrap();
            let key = format!(
                r"{}\{}",
                chrome.config.firefox_registry_root,
                setup::HOST_NAME
            );
            assert!(
                std::process::Command::new("reg")
                    .args([
                        "add",
                        &key,
                        "/ve",
                        "/d",
                        other_manifest.to_str().unwrap(),
                        "/f",
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
    }

    let offer = core.firefox_setup_offer().unwrap();
    assert!(
        core.firefox_setup(Origin::Ui, offer.offer_id)
            .await
            .is_err()
    );
    assert!(
        keys.chrome_owner().await.unwrap().is_none(),
        "refused Firefox setup must roll back newly created owner credential even when setup.json exists"
    );
    assert!(
        chrome
            .owner
            .credential_missing
            .load(std::sync::atomic::Ordering::SeqCst),
        "credential_missing flag must be restored on rollback"
    );
    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn receipted_firefox_reconnects_through_open_firefox_store_and_blocks_debug_api() {
    let (core, _) = core_with_keys("firefox-receipted-reconnect").await;
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    setup::install_for(
        &chrome.config,
        state,
        &core.shared.instructions.own_home,
        "Mozilla Firefox",
    )
    .unwrap();
    let helper = state.join("bin").join(setup::helper_name());
    let earlier = state.parent().unwrap().join("earlier-receipted/host.json");
    std::fs::create_dir_all(earlier.parent().unwrap()).unwrap();
    std::fs::write(
        &earlier,
        serde_json::to_vec(&json!({
            "name": setup::HOST_NAME,
            "path": helper,
            "type": "stdio",
            "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
        }))
        .unwrap(),
    )
    .unwrap();
    let key = format!(
        r"{}\{}",
        chrome.config.firefox_registry_root,
        setup::HOST_NAME
    );
    assert!(
        std::process::Command::new("reg")
            .args(["add", &key, "/ve", "/d", earlier.to_str().unwrap(), "/f"])
            .status()
            .unwrap()
            .success()
    );
    // Passive view detects still_linked -> OtherOwner + Reconnect, never Ready, even when the owned window is open.
    *chrome.owner.firefox_pairing.lock().unwrap() = (PairingState::WindowOpen, None);
    let open_view = setup_view(&core.shared).unwrap();
    assert_eq!(open_view.pairing_state, PairingState::OtherOwner);
    assert_eq!(
        open_view.addon.unwrap().action,
        Some(super::super::addon::AddonAction::Reconnect)
    );
    *chrome.owner.firefox_pairing.lock().unwrap() = (PairingState::WindowClosed, None);
    let view = setup_view(&core.shared).unwrap();
    assert_eq!(view.pairing_state, PairingState::OtherOwner);
    assert_eq!(
        view.addon.unwrap().action,
        Some(super::super::addon::AddonAction::Reconnect)
    );
    // Ordinary Add-ons click (OpenFirefoxStore) must not swap HKCU even with UI origin.
    assert!(
        core.chrome_control(
            Origin::Ui,
            crate::chrome_control::ChromeControlRequest::OpenFirefoxStore {},
        )
        .await
        .is_err()
    );
    let reg_out = std::process::Command::new("reg")
        .args(["query", &key, "/ve"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&reg_out.stdout).contains(earlier.to_str().unwrap()),
        "ordinary Add-ons click must leave HKCU unchanged"
    );
    // DebugApi cannot press Reconnect.
    let debug_err = core
        .chrome_control(
            Origin::DebugApi,
            crate::chrome_control::ChromeControlRequest::ReconnectFirefox {},
        )
        .await
        .unwrap_err();
    assert_eq!(
        debug_err.message,
        "Firefox is still linked to an earlier Vibe Work installation."
    );
    // UI Reconnect replaces it and emits the one-time setup notice.
    let done = core
        .chrome_control(
            Origin::Ui,
            crate::chrome_control::ChromeControlRequest::ReconnectFirefox {},
        )
        .await
        .unwrap();
    let CommandResult::ChromeControl {
        hint: Some(hint), ..
    } = done
    else {
        panic!("expected one-time setup notice: {done:?}");
    };
    assert!(hint.contains("old Firefox connection"), "{hint}");
    assert_ne!(
        setup_view(&core.shared).unwrap().pairing_state,
        PairingState::OtherOwner
    );
    core.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn windows_junction_missing_leaf_and_helper_alias_leave_hkcu_unchanged() {
    let (core, _) = core_with_keys("firefox-hkcu-junction").await;
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    let helper = state.join("bin").join(setup::helper_name());
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    std::fs::write(&helper, b"helper").unwrap();
    let real_dir = state.parent().unwrap().join("real-junction-target");
    std::fs::create_dir_all(&real_dir).unwrap();
    let junction = state.parent().unwrap().join("ff-hkcu-junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&real_dir)
        .status()
        .unwrap();
    assert!(status.success());

    let key = format!(
        r"{}\{}",
        chrome.config.firefox_registry_root,
        setup::HOST_NAME
    );
    // 1. Missing manifest leaf under a junction ancestor: refused, HKCU unchanged.
    let missing_under_junction = junction.join("missing.json");
    let missing_val = missing_under_junction.to_string_lossy().into_owned();
    assert!(
        std::process::Command::new("reg")
            .args(["add", &key, "/ve", "/d", &missing_val, "/f"])
            .status()
            .unwrap()
            .success()
    );
    let view = setup_view(&core.shared).unwrap();
    assert_ne!(view.pairing_state, PairingState::WindowClosed);
    assert_ne!(view.pairing_state, PairingState::OtherOwner);
    let offer = core.firefox_setup_offer().unwrap();
    assert!(
        core.firefox_setup(Origin::Ui, offer.offer_id)
            .await
            .is_err()
    );
    let reg_out = std::process::Command::new("reg")
        .args(["query", &key, "/ve"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&reg_out.stdout).contains(&missing_val));

    // 2. Plain foreign manifest naming our live helper through a junction ancestor: refused, HKCU unchanged.
    let bin_junction = state.parent().unwrap().join("ff-bin-hkcu-junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&bin_junction)
        .arg(helper.parent().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    let plain_manifest = real_dir.join("host.json");
    let plain_val = plain_manifest.to_string_lossy().into_owned();
    std::fs::write(
        &plain_manifest,
        serde_json::to_vec(&json!({
            "name": setup::HOST_NAME,
            "path": bin_junction.join(setup::helper_name()),
            "type": "stdio",
            "allowed_extensions": [setup::FIREFOX_EXTENSION_ID]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        std::process::Command::new("reg")
            .args(["add", &key, "/ve", "/d", &plain_val, "/f"])
            .status()
            .unwrap()
            .success()
    );
    let view2 = setup_view(&core.shared).unwrap();
    assert_ne!(view2.pairing_state, PairingState::OtherOwner);
    assert_ne!(view2.pairing_state, PairingState::WindowClosed);
    let offer2 = core.firefox_setup_offer().unwrap();
    assert!(
        core.firefox_setup(Origin::Ui, offer2.offer_id)
            .await
            .is_err()
    );
    let reg_out2 = std::process::Command::new("reg")
        .args(["query", &key, "/ve"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&reg_out2.stdout).contains(&plain_val));
    core.shutdown().await;
}
