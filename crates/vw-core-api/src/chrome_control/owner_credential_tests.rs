//! Owner-key recovery and browser-local removal/reconnect, using an isolated memory device store and scripted owner.
use super::*;
use serde_json::json;
use std::sync::{Arc, atomic::Ordering};

pub(super) async fn memory_keys(root: &std::path::Path) -> Arc<vw_keys::KeyService> {
    keys_with(root, vw_vault::remember::MemoryDeviceStore::default()).await
}

pub(super) async fn keys_without_keyring(root: &std::path::Path) -> Arc<vw_keys::KeyService> {
    keys_with(root, vw_vault::remember::MemoryDeviceStore::temporary()).await
}

pub(super) async fn keys_with(
    root: &std::path::Path,
    store: impl vw_vault::remember::DeviceSecretStore + 'static,
) -> Arc<vw_keys::KeyService> {
    vw_keys::KeyService::start(vw_keys::KeyServiceConfig {
        managed_vault: None,
        vault: vw_vault::VaultConfig {
            location: vw_vault::location::VaultLocation::explicit(root.join("vault")),
            device_store: Arc::new(store),
            kdf: vw_vault::KdfParams::default(),
            device_name: "test".into(),
        },
        proxy: vw_keyproxy::ProxyConfig::default(),
        test_api_base: "http://127.0.0.1:1".into(),
        settings_path: root.join("keys.json"),
        existing: vw_keys::ExistingKeys {
            dotenv: root.join(".env"),
            keyring: Arc::new(vw_keys::existing::MemoryVibeKeyring::default()),
        },
    })
    .await
    .unwrap()
}

/// A fresh app profile can inherit the browser helper and Edge registration without inheriting
/// the app's owner credential. The person's Chrome setup must create that credential even though
/// the shared helper already has a setup receipt.
#[cfg(feature = "your-edge")]
#[tokio::test]
async fn chrome_setup_creates_missing_owner_after_edge_was_set_up() {
    let name = "chrome-owner-after-edge-setup";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    let registration = registry_native_tests::TestRoot::new(name);
    let core = crate::offline_core::start_with(name, |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        config.keys = Some(keys.clone());
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
        config.chrome_control.launcher = Some(Arc::new(|_| Ok(())));
        config.chrome_control.windows_registry_root =
            format!(r"{}\Chrome\NativeMessagingHosts", registration.key());
        config.chrome_control.edge_registry_root = format!(r"{}\Edge", registration.key());
        config.chrome_control.firefox_registry_root = format!(r"{}\Firefox", registration.key());
    })
    .await;
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    setup::install_for(
        &chrome.config,
        state,
        &core.shared.instructions.own_home,
        "Microsoft Edge",
    )
    .unwrap();
    assert!(keys.chrome_owner().await.unwrap().is_none());
    let crate::CommandResult::ChromeControl {
        offer: Some(offer), ..
    } = core
        .chrome_control(crate::Origin::Ui, ChromeControlRequest::OfferSetup {})
        .await
        .unwrap()
    else {
        panic!("Chrome setup offer")
    };
    core.chrome_control(
        crate::Origin::Ui,
        ChromeControlRequest::Setup {
            offer_id: offer.offer_id,
        },
    )
    .await
    .unwrap();
    assert!(
        keys.chrome_owner().await.unwrap().is_some(),
        "the person's Chrome setup creates the missing owner credential"
    );
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Google Chrome"
    ));
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Microsoft Edge"
    ));
    core.shutdown().await;
    keys.shutdown().await;
}

/// A review-only store listing still permits a person's native Edge setup. A pre-existing
/// shared receipt must not prevent that explicit setup from restoring the missing owner key.
#[cfg(feature = "your-edge")]
#[tokio::test]
async fn edge_setup_in_store_review_creates_missing_owner_after_chrome_setup() {
    let name = "edge-owner-review-after-chrome";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    let registration = registry_native_tests::TestRoot::new(name);
    let core = crate::offline_core::start_with(name, |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        let install_root = dir.join("install");
        vw_vibe_install::extension_store::save(
            &install_root,
            Some(vw_vibe_install::ExtensionStore::Review),
        )
        .unwrap();
        config.vibe_install = Some(vw_vibe_install::VibeInstaller::new(
            vw_vibe_install::InstallerConfig {
                root: install_root,
                sources: vw_vibe_install::Sources::pinned(&vw_vibe_install::this_target()),
                parent_env: Vec::new(),
                extra_env: Vec::new(),
                discovery: vw_supervisor::Discovery {
                    explicit: None,
                    path_var: None,
                    home: None,
                },
                limits: vw_vibe_install::Limits::default(),
            },
        ));
        config.keys = Some(keys.clone());
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
        config.chrome_control.windows_registry_root = format!(r"{}\Chrome", registration.key());
        config.chrome_control.edge_registry_root = format!(r"{}\Edge", registration.key());
    })
    .await;
    assert!(commands::store_review(&core.shared));
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    setup::install_for(
        &chrome.config,
        state,
        &core.shared.instructions.own_home,
        "Google Chrome",
    )
    .unwrap();
    assert!(keys.chrome_owner().await.unwrap().is_none());
    let crate::CommandResult::ChromeControl {
        offer: Some(offer), ..
    } = core
        .chrome_control(crate::Origin::Ui, ChromeControlRequest::OfferEdgeSetup {})
        .await
        .unwrap()
    else {
        panic!("Edge setup offer")
    };
    core.chrome_control(
        crate::Origin::Ui,
        ChromeControlRequest::SetupEdge {
            offer_id: offer.offer_id,
        },
    )
    .await
    .unwrap();
    assert!(
        keys.chrome_owner().await.unwrap().is_some(),
        "the person's Edge setup creates the missing owner even during Store review"
    );
    core.shutdown().await;
    keys.shutdown().await;
}

/// An installed browser left by an older profile must not force a person to remove every browser.
/// The Debug API cannot replace the owner identity; only the app window's Connect may do that.
#[tokio::test]
async fn missing_owner_with_existing_chrome_registration_recovers_only_on_window_connect() {
    let name = "chrome-owner-existing-registration";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    keys.create_chrome_owner().await.unwrap();
    let old_owner = keys.chrome_owner().await.unwrap().unwrap();
    let registration = registry_native_tests::TestRoot::new(name);
    let core = crate::offline_core::start_with(name, |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        config.keys = Some(keys.clone());
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
        config.chrome_control.launcher = Some(Arc::new(|_| Ok(())));
        config.chrome_control.windows_registry_root =
            format!(r"{}\Chrome\NativeMessagingHosts", registration.key());
        config.chrome_control.edge_registry_root = format!(r"{}\Edge", registration.key());
        config.chrome_control.firefox_registry_root = format!(r"{}\Firefox", registration.key());
    })
    .await;
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    setup::install_for(
        &chrome.config,
        state,
        &core.shared.instructions.own_home,
        "Google Chrome",
    )
    .unwrap();
    #[cfg(feature = "your-edge")]
    setup::register_edge(&chrome.config, state).unwrap();
    #[cfg(feature = "your-firefox")]
    setup::install_for(
        &chrome.config,
        state,
        &core.shared.instructions.own_home,
        "Mozilla Firefox",
    )
    .unwrap();
    keys.delete_chrome_owner().await.unwrap();
    assert!(owner::start(&core.shared).await.is_err());
    assert!(keys.chrome_owner().await.unwrap().is_none());
    assert!(
        core.chrome_control(crate::Origin::DebugApi, ChromeControlRequest::Connect {})
            .await
            .is_err()
    );
    assert!(keys.chrome_owner().await.unwrap().is_none());
    let driven = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let window_drive = Arc::clone(&driven);
    core.set_window_drive(move || window_drive.load(Ordering::SeqCst));
    assert!(
        core.chrome_control(crate::Origin::Ui, ChromeControlRequest::Connect {})
            .await
            .is_err()
    );
    assert!(
        keys.chrome_owner().await.unwrap().is_none(),
        "a local process driving the window cannot mint the owner credential"
    );
    driven.store(false, Ordering::SeqCst);
    core.chrome_control(crate::Origin::Ui, ChromeControlRequest::Connect {})
        .await
        .unwrap();
    let new_owner = keys.chrome_owner().await.unwrap().unwrap();
    assert!(
        new_owner.expose() != old_owner.expose(),
        "recovery creates a fresh identity, so old browser pairings need fresh consent"
    );
    assert!(!chrome.owner.credential_missing.load(Ordering::SeqCst));
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Google Chrome"
    ));
    #[cfg(feature = "your-edge")]
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Microsoft Edge"
    ));
    #[cfg(feature = "your-firefox")]
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Mozilla Firefox"
    ));
    core.shutdown().await;
    keys.shutdown().await;
}

/// Opening a Firefox agent window is not a setup click. It cannot replace a missing shared
/// owner identity, even if the Firefox helper registration is already present.
#[cfg(feature = "your-firefox")]
#[tokio::test]
async fn firefox_window_open_does_not_create_a_missing_browser_owner() {
    let name = "firefox-open-missing-owner";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    let core = crate::offline_core::start_with(name, |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        config.keys = Some(keys.clone());
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
    })
    .await;
    core.shared
        .chrome_control
        .set_browser_enabled(agent_browser::Browser::Firefox, true)
        .unwrap();
    let _ = core
        .chrome_control(
            crate::Origin::DebugApi,
            ChromeControlRequest::OpenFirefox {},
        )
        .await;
    assert!(
        keys.chrome_owner().await.unwrap().is_none(),
        "an agent's Firefox window-open must not mint a browser credential"
    );
    core.shutdown().await;
    keys.shutdown().await;
}

/// The Debug API can request a setup offer, but a local process cannot use that offer to mint
/// the shared browser credential. The person's window must confirm setup.
#[cfg(feature = "your-firefox")]
#[tokio::test]
async fn firefox_debug_api_setup_does_not_create_a_missing_browser_owner() {
    let name = "firefox-setup-missing-owner";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    let core = crate::offline_core::start_with(name, |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        config.keys = Some(keys.clone());
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
    })
    .await;
    let crate::CommandResult::ChromeControl {
        offer: Some(offer), ..
    } = core
        .chrome_control(
            crate::Origin::DebugApi,
            ChromeControlRequest::OfferFirefoxSetup {},
        )
        .await
        .unwrap()
    else {
        panic!("Firefox setup offer")
    };
    let _ = core
        .chrome_control(
            crate::Origin::DebugApi,
            ChromeControlRequest::SetupFirefox {
                offer_id: offer.offer_id,
            },
        )
        .await;
    assert!(
        keys.chrome_owner().await.unwrap().is_none(),
        "a local process cannot mint a browser credential through Firefox setup"
    );
    core.shutdown().await;
    keys.shutdown().await;
}

#[cfg(feature = "your-edge")]
#[tokio::test]
async fn removing_the_only_selected_browser_deletes_its_owner_and_setup() {
    for edge in [false, true] {
        let name = format!("single-browser-owner-{edge}");
        let root = std::env::var_os("VW_TEST_ROOT")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join(format!("{name}-{}", std::process::id()));
        let keys = memory_keys(&root).await;
        keys.create_chrome_owner().await.unwrap();
        let registration = registry_native_tests::TestRoot::new(&name);
        let core = crate::offline_core::start_with(&name, |config, dir| {
            let package = dir.join("package");
            std::fs::create_dir_all(package.join("bin")).unwrap();
            std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
            config.keys = Some(keys.clone());
            config.chrome_control.package = Some(package);
            config.chrome_control.user_home = Some(dir.join("home"));
            config.chrome_control.macos = Some(false);
            config.chrome_control.windows_registry_root = format!(r"{}\Chrome", registration.key());
            config.chrome_control.edge_registry_root = format!(r"{}\Edge", registration.key());
        })
        .await;
        let chrome = &core.shared.chrome_control;
        let state = chrome.dir().unwrap();
        setup::install_for(
            &chrome.config,
            state,
            &core.shared.instructions.own_home,
            if edge {
                "Microsoft Edge"
            } else {
                "Google Chrome"
            },
        )
        .unwrap();
        let files = setup::receipt_files(&chrome.config, state).unwrap();
        chrome.owner.answering(|name, _| match name {
            "owner.browserUnpair" => json!({"unpaired":true}),
            _ => json!({"applied":true}),
        });
        core.chrome_control(
            crate::Origin::Ui,
            if edge {
                ChromeControlRequest::RemoveEdge {}
            } else {
                ChromeControlRequest::Remove {}
            },
        )
        .await
        .unwrap();
        assert!(
            keys.chrome_owner().await.unwrap().is_none(),
            "only one browser was selected"
        );
        assert!(!chrome.owner.is_running());
        assert!(!state.exists(), "remaining state: {}", state.display());
        for file in files {
            assert!(!file.exists(), "remaining file: {}", file.display());
        }
        core.shutdown().await;
        keys.shutdown().await;
    }
}

#[tokio::test]
async fn deleted_owner_credential_names_remove_then_connect_for_both_cards() {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("browser-owner-credential-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    keys.create_chrome_owner().await.unwrap();
    let core = crate::offline_core::start_with("browser-missing-owner", |config, dir| {
        config.keys = Some(keys.clone());
        config.chrome_control.package = Some(dir.join("package"));
    })
    .await;
    test_support::answering(&core.shared, |_, _| json!({}));
    let chrome = &core.shared.chrome_control;
    chrome.owner.stop().await;
    let state = chrome.dir().unwrap();
    std::fs::write(
        state.join("setup.json"),
        br#"{"files":[],"browsers":["Google Chrome","Microsoft Edge"],"selectedBrowsers":["Google Chrome","Microsoft Edge"],"userData":[]}"#,
    )
    .unwrap();
    // Delete outside the core's Remove workflow: its old registration and pairing still exist.
    keys.delete_chrome_owner().await.unwrap();
    assert!(owner::start(&core.shared).await.is_err());
    let view = core.chrome_view();
    for (setup, button) in std::iter::once((&view.setup, "Connect Chrome"))
        .chain(view.edge.as_deref().map(|edge| (edge, "Connect Edge")))
    {
        let addon = setup.addon.as_ref().unwrap();
        assert_eq!(
            serde_json::to_value(addon.state).unwrap(),
            "ownerCredentialMissing"
        );
        assert_eq!(serde_json::to_value(addon.action).unwrap(), "remove");
        assert!(addon.instruction.contains("Remove…"));
        assert!(addon.instruction.contains(button));
    }
    if let Some(edge) = &view.edge {
        let reason =
            availability::reason(edge.addon.as_ref().unwrap(), agent_browser::Browser::Edge);
        assert!(
            reason.contains(&format!("{} card", vw_vocabulary::texts::EDGE_NAME)),
            "{reason}"
        );
        assert!(
            !reason.contains(vw_vocabulary::texts::CHROME_NAME),
            "{reason}"
        );
    }
    assert!(
        core.chrome_control(
            crate::Origin::DebugApi,
            commands::ChromeControlRequest::Connect {}
        )
        .await
        .is_err()
    );
    core.chrome_control(crate::Origin::Ui, commands::ChromeControlRequest::Remove {})
        .await
        .unwrap();
    assert_eq!(
        core.chrome_view().setup.addon.unwrap().state,
        AddonState::NotSetUp
    );
    let receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(state.join("setup.json")).unwrap()).unwrap();
    assert_eq!(receipt["browsers"], json!(["Microsoft Edge"]));
    assert!(
        chrome.owner.credential_missing.load(Ordering::SeqCst),
        "the remaining browser still needs its old registration removed"
    );
    #[cfg(feature = "your-edge")]
    {
        assert_eq!(
            core.chrome_view().edge.unwrap().addon.unwrap().state,
            AddonState::OwnerCredentialMissing
        );
        core.chrome_control(
            crate::Origin::Ui,
            commands::ChromeControlRequest::RemoveEdge {},
        )
        .await
        .unwrap();
        assert!(!state.exists(), "last removal cleans the shared setup");
        let view = core.chrome_view();
        assert_eq!(view.setup.addon.unwrap().state, AddonState::NotSetUp);
        assert_eq!(
            view.edge.unwrap().addon.unwrap().state,
            AddonState::NotSetUp
        );
        assert!(!chrome.owner.credential_missing.load(Ordering::SeqCst));
    }
    assert!(
        keys.chrome_owner().await.unwrap().is_none(),
        "reading a missing credential must never mint one"
    );
    core.shutdown().await;
    keys.shutdown().await;
}

#[cfg(feature = "your-edge")]
#[tokio::test]
async fn browser_removal_preserves_the_owner_key_until_the_last_registration() {
    use crate::Origin;
    for edge_first in [false, true] {
        let name = format!("browser-owner-last-{edge_first}");
        let root = std::env::var_os("VW_TEST_ROOT")
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
            .join(format!("{name}-{}", std::process::id()));
        let keys = memory_keys(&root).await;
        keys.create_chrome_owner().await.unwrap();
        let original = keys.chrome_owner().await.unwrap().unwrap();
        let registration = registry_native_tests::TestRoot::new(&name);
        let core = crate::offline_core::start_with(&name, |config, dir| {
            let package = dir.join("package");
            std::fs::create_dir_all(package.join("bin")).unwrap();
            std::fs::write(
                package.join("bin").join(setup::helper_name()),
                b"shared helper",
            )
            .unwrap();
            config.keys = Some(keys.clone());
            config.chrome_control.package = Some(package);
            config.chrome_control.user_home = Some(dir.join("home"));
            config.chrome_control.windows_registry_root =
                format!(r"{}\NativeMessagingHosts", registration.key());
            config.chrome_control.edge_registry_root =
                format!(r"{}\Edge\NativeMessagingHosts", registration.key());
        })
        .await;
        let chrome = &core.shared.chrome_control;
        let state = chrome.dir().unwrap();
        let helper = state.join("bin").join(setup::helper_name());
        setup::install(&chrome.config, state, &core.shared.instructions.own_home).unwrap();
        setup::register_edge(&chrome.config, state).unwrap();
        chrome.owner.answering(|name, _| {
            if name == "owner.browserUnpair" {
                json!({"unpaired":true})
            } else {
                json!({"applied":true})
            }
        });
        let remove = || {
            if edge_first {
                ChromeControlRequest::RemoveEdge {}
            } else {
                ChromeControlRequest::Remove {}
            }
        };
        core.chrome_control(Origin::Ui, remove()).await.unwrap();
        // A poll already in flight may still name both browsers and their shared fingerprint.
        owner::update_pairing(
            &Arc::downgrade(&core.shared),
            &json!({"structuredContent":{
                "profiles":[{"profileId":"chrome:one","connected":true},
                            {"profileId":"edge:one","connected":true}],
                "ownerFingerprint":"0123456789abcdef"
            }}),
        );
        let (removed, remaining) = if edge_first {
            (&chrome.owner.edge_pairing, &chrome.owner.pairing)
        } else {
            (&chrome.owner.pairing, &chrome.owner.edge_pairing)
        };
        assert_eq!(*removed.lock().unwrap(), (PairingState::Unknown, None));
        assert_eq!(
            *remaining.lock().unwrap(),
            (PairingState::Paired, Some("0123456789abcdef".into()))
        );
        assert!(
            keys.chrome_owner()
                .await
                .unwrap()
                .is_some_and(|key| key.expose() == original.expose()),
            "the other browser retains exactly its existing owner key"
        );
        assert!(helper.is_file());
        assert!(chrome.owner.is_running());
        let last = if edge_first {
            ChromeControlRequest::Remove {}
        } else {
            ChromeControlRequest::RemoveEdge {}
        };
        core.chrome_control(Origin::Ui, last).await.unwrap();
        assert!(keys.chrome_owner().await.unwrap().is_none());
        assert!(!state.exists());
        assert!(!chrome.owner.is_running());
        core.shutdown().await;
        keys.shutdown().await;
    }
}

#[cfg(feature = "your-edge")]
#[tokio::test]
async fn reconnecting_removed_chrome_keeps_edges_owner_key_and_registration() {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("browser-owner-reconnect-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    keys.create_chrome_owner().await.unwrap();
    let original = keys.chrome_owner().await.unwrap().unwrap();
    let registration = registry_native_tests::TestRoot::new("browser-reconnect-owner");
    let core = crate::offline_core::start_with("browser-reconnect-owner", |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(
            package.join("bin").join(setup::helper_name()),
            b"shared helper",
        )
        .unwrap();
        config.keys = Some(keys.clone());
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
        config.chrome_control.launcher = Some(Arc::new(|_| Ok(())));
        config.chrome_control.windows_registry_root =
            format!(r"{}\NativeMessagingHosts", registration.key());
        config.chrome_control.edge_registry_root =
            format!(r"{}\Edge\NativeMessagingHosts", registration.key());
    })
    .await;
    let chrome = &core.shared.chrome_control;
    let state = chrome.dir().unwrap();
    setup::install(&chrome.config, state, &core.shared.instructions.own_home).unwrap();
    setup::register_edge(&chrome.config, state).unwrap();
    chrome.owner.answering(|name, _| match name {
        "owner.browserUnpair" => json!({"unpaired":true}),
        "owner.enroll.mint" => json!({"none":"no_waiting"}),
        _ => json!({"applied":true}),
    });
    core.chrome_control(crate::Origin::Ui, ChromeControlRequest::Remove {})
        .await
        .unwrap();
    let crate::CommandResult::ChromeControl {
        offer: Some(offer), ..
    } = core
        .chrome_control(crate::Origin::Ui, ChromeControlRequest::OfferSetup {})
        .await
        .unwrap()
    else {
        panic!("setup offer")
    };
    core.chrome_control(
        crate::Origin::Ui,
        ChromeControlRequest::Setup {
            offer_id: offer.offer_id,
        },
    )
    .await
    .unwrap();
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Google Chrome"
    ));
    assert!(setup::registered(
        &chrome.config,
        Some(state),
        "Microsoft Edge"
    ));
    assert!(
        keys.chrome_owner()
            .await
            .unwrap()
            .is_some_and(|key| key.expose() == original.expose())
    );
    core.shutdown().await;
    keys.shutdown().await;
}

/// PREDICT: on a computer without a system keyring the app's fallback store keeps nothing, so reading the owner
/// identity found none and both cards said "Browser credential missing / Remove, then Connect", whose Remove and
/// Connect only led back to the same text. Now the read names the keyring and its next step, and the card does not
/// claim a missing credential.
#[tokio::test]
async fn no_system_keyring_is_named_not_reported_as_a_missing_credential() {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("browser-owner-no-keyring-{}", std::process::id()));
    let keys = keys_with(&root, vw_vault::remember::MemoryDeviceStore::temporary()).await;
    let core = crate::offline_core::start_with("browser-owner-no-keyring", |config, dir| {
        config.keys = Some(keys.clone());
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
        std::fs::create_dir_all(dir.join("package/bin")).unwrap();
        std::fs::write(
            dir.join("package/bin").join(setup::helper_name()),
            b"helper",
        )
        .unwrap();
        config.chrome_control.package = Some(dir.join("package"));
    })
    .await;
    test_support::answering(&core.shared, |_, _| json!({}));
    let chrome = &core.shared.chrome_control;
    chrome.owner.stop().await;
    std::fs::write(
        chrome.dir().unwrap().join("setup.json"),
        br#"{"files":[],"browsers":["Google Chrome"],"selectedBrowsers":["Google Chrome"],"userData":[]}"#,
    )
    .unwrap();
    let refused = owner::start(&core.shared).await.unwrap_err();
    assert_eq!(
        refused,
        vw_vocabulary::texts::CHROME_OWNER_STORE_UNAVAILABLE,
        "the reason names the system keyring and the next step"
    );
    assert!(!chrome.owner.credential_missing.load(Ordering::SeqCst));
    assert_ne!(
        core.chrome_view().setup.addon.unwrap().state,
        AddonState::OwnerCredentialMissing
    );
    core.shutdown().await;
    keys.shutdown().await;
}
