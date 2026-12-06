//! Windows: an earlier installation's registry link is shown by the RENDERED Chrome and Edge cards (the view Settings
//! gets) with one Reconnect, and the request Settings' button sends replaces it. Each test plants a real HKCU value
//! that points through another manifest file naming this helper.
#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test fixtures and setup assertions panic on failure"
)]
use super::addon::AddonAction;
use super::{
    AddonState, ChromeControlRequest, PairingState, owner_credential_tests::memory_keys, setup,
};
use crate::{CommandResult, Origin};
use std::sync::Arc;

const CHROME: &str = "Google Chrome";
const EDGE: &str = "Microsoft Edge";

struct Rig {
    core: crate::Core,
    keys: Arc<vw_keys::KeyService>,
    _root: super::registry_native_tests::TestRoot,
}

async fn rig(name: &str) -> Rig {
    rig_with(name, false, false).await
}

/// `review`: the extension store is in Google's review (Chrome Connect is refused). `policy`: Edge's policy blocks the
/// native host (Edge Connect is refused).
async fn rig_with(name: &str, review: bool, policy: bool) -> Rig {
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = memory_keys(&root).await;
    keys.create_chrome_owner().await.unwrap();
    let registration = super::registry_native_tests::TestRoot::new(name);
    let core = crate::offline_core::start_with(name, |config, dir| {
        let package = dir.join("package");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join(setup::helper_name()), b"helper").unwrap();
        if review {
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
        }
        if policy {
            config.chrome_control.edge_policy =
                Some(serde_json::json!({"NativeMessagingBlocklist": [setup::HOST_NAME]}));
        }
        config.keys = Some(Arc::clone(&keys));
        config.chrome_control.package = Some(package);
        config.chrome_control.user_home = Some(dir.join("home"));
        config.chrome_control.macos = Some(false);
        config.chrome_control.launcher = Some(Arc::new(|_| Ok(())));
        config.chrome_control.edge_launcher = Some(Arc::new(|_| Ok(())));
        config.chrome_control.windows_registry_root = format!(r"{}\Chrome", registration.key());
        config.chrome_control.edge_registry_root = format!(r"{}\Edge", registration.key());
    })
    .await;
    Rig {
        core,
        keys,
        _root: registration,
    }
}

impl Rig {
    fn install(&self, browser: &str) {
        let chrome = &self.core.shared.chrome_control;
        let state = chrome.dir().unwrap();
        // Edge's policy (when the rig has one) blocks only Connect, not the receipt the test needs.
        let mut config = chrome.config.clone();
        config.edge_policy = None;
        if browser == EDGE && setup::registered(&chrome.config, Some(state), CHROME) {
            setup::register_edge(&config, state).unwrap();
        } else {
            setup::install_for(
                &chrome.config,
                state,
                &self.core.shared.instructions.own_home,
                browser,
            )
            .unwrap();
        }
    }

    fn key(&self, browser: &str) -> String {
        let config = &self.core.shared.chrome_control.config;
        let root = if browser == EDGE {
            &config.edge_registry_root
        } else {
            &config.windows_registry_root
        };
        format!(r"{root}\{}", setup::HOST_NAME)
    }

    fn value(&self, browser: &str) -> String {
        super::extension_registry::host_value(
            &self.key(browser),
            &super::extension_registry::Native,
        )
        .unwrap()
        .unwrap_or_default()
    }

    fn set_value(&self, browser: &str, value: &str) {
        let key = self.key(browser);
        assert!(
            std::process::Command::new("reg")
                .args(["add", &key, "/ve", "/d", value, "/f"])
                .status()
                .unwrap()
                .success()
        );
    }

    /// Another manifest file naming THIS helper, linked into the browser's key (what a reinstall leaves behind).
    fn plant(&self, browser: &str) -> String {
        let chrome = &self.core.shared.chrome_control;
        let state = chrome.dir().unwrap();
        let helper = state.join("bin").join(setup::helper_name());
        let file = state
            .parent()
            .unwrap()
            .join("earlier")
            .join(format!("{}.json", browser.replace(' ', "-")));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            setup::manifest_for_test(&helper, &chrome.config, browser),
        )
        .unwrap();
        let value = file.to_string_lossy().into_owned();
        self.set_value(browser, &value);
        value
    }

    fn own(&self, browser: &str) -> String {
        let state = self.core.shared.chrome_control.dir().unwrap().to_owned();
        setup::windows_native_path_for_test(&setup::manifest_path_for_test(&state, browser))
    }

    /// The card Settings renders for `browser`: its state, its setup state and its one button.
    fn card(&self, browser: &str) -> (AddonState, Option<AddonAction>, setup::SetupState) {
        let view = super::commands::view(&self.core.shared);
        let setup = if browser == EDGE {
            *view.edge.expect("edge card")
        } else {
            view.setup
        };
        let addon = setup.addon.expect("addon");
        (addon.state, addon.action, setup.state)
    }

    /// The request sequence the Settings Connect/Reconnect button sends (useChromeControl.ts `connect`).
    async fn press(&self, browser: &str) -> Result<(), String> {
        self.press_as(browser, Origin::Ui).await
    }

    async fn press_as(&self, browser: &str, origin: Origin) -> Result<(), String> {
        let (_, _, state) = self.card(browser);
        let edge = browser == EDGE;
        let result = if state == setup::SetupState::NotSetUp {
            let offer = self
                .core
                .chrome_control(
                    origin,
                    if edge {
                        ChromeControlRequest::OfferEdgeSetup {}
                    } else {
                        ChromeControlRequest::OfferSetup {}
                    },
                )
                .await
                .map_err(|e| e.message)?;
            let CommandResult::ChromeControl {
                offer: Some(offer), ..
            } = offer
            else {
                return Err("no offer".into());
            };
            let offer_id = offer.offer_id;
            self.core
                .chrome_control(
                    origin,
                    if edge {
                        ChromeControlRequest::SetupEdge { offer_id }
                    } else {
                        ChromeControlRequest::Setup { offer_id }
                    },
                )
                .await
        } else {
            self.core
                .chrome_control(
                    origin,
                    if edge {
                        ChromeControlRequest::OpenEdgeStore {}
                    } else {
                        ChromeControlRequest::Connect {}
                    },
                )
                .await
        };
        result.map(|_| ()).map_err(|e| e.message)
    }

    async fn finish(self) {
        self.core.shutdown().await;
        self.keys.shutdown().await;
    }
}

/// Receipt present: the card shows the line and ONE Reconnect at once; the Settings request replaces the value.
#[tokio::test]
async fn receipted_browsers_show_reconnect_and_one_press_replaces() {
    let rig = rig("elc-receipted").await;
    rig.install(CHROME);
    rig.install(EDGE);
    for browser in [CHROME, EDGE] {
        let planted = rig.plant(browser);
        assert_eq!(rig.card(browser).0, AddonState::OtherOwner, "{browser}");
        assert_eq!(
            rig.card(browser).1,
            Some(AddonAction::Reconnect),
            "{browser}"
        );
        assert_eq!(rig.value(browser), planted, "a read changes nothing");
        let _ = rig.press(browser).await;
        assert_eq!(
            rig.value(browser),
            rig.own(browser),
            "{browser}: one press replaces"
        );
        assert_ne!(rig.card(browser).0, AddonState::OtherOwner, "{browser}");
    }
    rig.finish().await;
}

/// Add-browser case: Edge is not in the receipt. The card says "still linked" with ONE Reconnect (not Connect Edge),
/// and the setup request the button sends presses it and replaces the value.
#[tokio::test]
async fn an_unreceipted_browser_shows_reconnect_and_its_setup_press_replaces() {
    let rig = rig("elc-unreceipted").await;
    rig.install(CHROME);
    let planted = rig.plant(EDGE);
    let (state, action, setup_state) = rig.card(EDGE);
    assert_eq!(setup_state, setup::SetupState::NotSetUp);
    assert_eq!(state, AddonState::OtherOwner);
    assert_eq!(action, Some(AddonAction::Reconnect));
    assert_eq!(rig.value(EDGE), planted);
    let _ = rig.press(EDGE).await;
    assert_eq!(
        rig.value(EDGE),
        rig.own(EDGE),
        "the setup press replaces the link"
    );
    rig.finish().await;
}

/// A still-live pairing never hides the swapped value: the card says "still linked", not Connected.
#[tokio::test]
async fn a_live_pairing_does_not_hide_a_swapped_value() {
    let rig = rig("elc-paired").await;
    rig.install(CHROME);
    rig.install(EDGE);
    let chrome = &rig.core.shared.chrome_control;
    chrome.owner.pairing.lock().unwrap().0 = PairingState::Paired;
    chrome.owner.edge_pairing.lock().unwrap().0 = PairingState::Paired;
    for browser in [CHROME, EDGE] {
        rig.plant(browser);
        let (state, action, _) = rig.card(browser);
        assert_eq!(state, AddonState::OtherOwner, "{browser}");
        assert_eq!(action, Some(AddonAction::Reconnect), "{browser}");
        // The press of that card replaces the value although the pairing is live.
        let _ = rig.press(browser).await;
        assert_eq!(
            rig.value(browser),
            rig.own(browser),
            "{browser}: one press replaces"
        );
        assert_ne!(
            rig.card(browser).0,
            AddonState::OtherOwner,
            "{browser} fixed"
        );
    }
    rig.finish().await;
}

/// A value naming a network share is not inspected (no wait) and not offered.
#[tokio::test]
async fn a_network_share_value_is_not_offered_and_does_not_wait() {
    let rig = rig("elc-unc").await;
    rig.install(CHROME);
    rig.set_value(CHROME, r"\\10.255.255.1\share\host.json");
    let started = std::time::Instant::now();
    let (state, action, _) = rig.card(CHROME);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_ne!(state, AddonState::OtherOwner);
    assert_ne!(action, Some(AddonAction::Reconnect));
    assert_eq!(rig.value(CHROME), r"\\10.255.255.1\share\host.json");
    rig.finish().await;
}

/// The Debug API acts as the person: the same setup and connect requests with `Origin::DebugApi` press the confirmed
/// offer and replace the value, for a receipted browser and for one that is not in the receipt.
#[tokio::test]
async fn the_debug_api_presses_the_confirmed_offer_like_the_settings_button() {
    let rig = rig("elc-debug-api").await;
    rig.install(CHROME);
    rig.install(EDGE);
    rig.plant(EDGE);
    assert_eq!(rig.card(EDGE).1, Some(AddonAction::Reconnect));
    let _ = rig.press_as(EDGE, Origin::DebugApi).await;
    assert_eq!(
        rig.value(EDGE),
        rig.own(EDGE),
        "receipt case: connect replaces"
    );
    rig.finish().await;
    let rig = self::rig("elc-debug-api-add").await;
    rig.install(CHROME);
    rig.plant(EDGE);
    let (state, action, setup_state) = rig.card(EDGE);
    assert_eq!(
        (state, action, setup_state),
        (
            AddonState::OtherOwner,
            Some(AddonAction::Reconnect),
            setup::SetupState::NotSetUp
        )
    );
    let _ = rig.press_as(EDGE, Origin::DebugApi).await;
    assert_eq!(
        rig.value(EDGE),
        rig.own(EDGE),
        "add-browser case: setup replaces"
    );
    rig.finish().await;
}

/// A profile that waits after "Not now" must not swallow the Reconnect: ONE press of the exact Settings request
/// replaces the value first, and the ask-again answer for the declined profile is still produced by the same press.
#[tokio::test]
async fn a_declined_profile_does_not_swallow_the_reconnect() {
    for (browser, profile) in [(CHROME, "chrome:Default"), (EDGE, "edge:Default")] {
        let rig = rig(&format!("elc-declined-{}", &profile[..4])).await;
        rig.install(CHROME);
        rig.install(EDGE);
        let chrome = &rig.core.shared.chrome_control;
        chrome
            .owner
            .answering(|_, _| serde_json::json!({"unpaired": true, "applied": true}));
        chrome.owner.approvals.decline_for_test(profile);
        rig.plant(browser);
        let (state, action, _) = rig.card(browser);
        assert_eq!(state, AddonState::OtherOwner, "{browser}");
        assert_eq!(action, Some(AddonAction::Reconnect), "{browser}");
        let result = rig
            .core
            .chrome_control(
                Origin::Ui,
                if browser == EDGE {
                    ChromeControlRequest::OpenEdgeStore {}
                } else {
                    ChromeControlRequest::Connect {}
                },
            )
            .await;
        assert_eq!(
            rig.value(browser),
            rig.own(browser),
            "{browser}: one press replaces"
        );
        if let Ok(CommandResult::ChromeControl { hint, .. }) = result {
            assert!(
                hint.unwrap_or_default().contains("Check connection"),
                "{browser}: the ask-again answer is still produced"
            );
        } else {
            panic!("{browser}: the press answers with the ask-again hint");
        }
        rig.finish().await;
    }
}

fn connect_request(browser: &str) -> ChromeControlRequest {
    if browser == EDGE {
        ChromeControlRequest::OpenEdgeStore {}
    } else {
        ChromeControlRequest::Connect {}
    }
}

/// A refused Connect leaves the registration alone: with the offer standing, the Debug API Connect is refused for
/// store review (Chrome) and for Edge's policy, before any registry write.
#[tokio::test]
async fn a_refused_connect_leaves_the_registry_value_unchanged() {
    let rig = rig_with("elc-review", true, false).await;
    rig.install(CHROME);
    let planted = rig.plant(CHROME);
    let _ = rig.card(CHROME);
    assert!(
        rig.core
            .shared
            .chrome_control
            .config
            .linked_earlier
            .offered(CHROME)
    );
    let refused = rig
        .core
        .chrome_control(Origin::DebugApi, connect_request(CHROME))
        .await;
    assert!(refused.is_err(), "store review refuses Connect");
    assert_eq!(rig.value(CHROME), planted, "review: HKCU unchanged");
    rig.finish().await;

    let rig = self::rig_with("elc-policy", false, true).await;
    rig.install(CHROME);
    rig.install(EDGE);
    let planted = rig.plant(EDGE);
    // Edge's policy removes its target from the status read, so the offer cannot be confirmed under it. Model the
    // order that matters (the offer was confirmed, then the policy appeared): confirm it with a policy-free copy of
    // the configuration, which shares the offer slot, and then send the owner's Connect.
    let chrome = &rig.core.shared.chrome_control;
    let mut open = chrome.config.clone();
    open.edge_policy = None;
    let _ = setup::view_for(
        &open,
        chrome.dir(),
        &rig.core.shared.instructions.own_home,
        EDGE,
    );
    assert!(
        chrome.config.linked_earlier.offered(EDGE),
        "the offer was confirmed"
    );
    let refused = rig
        .core
        .chrome_control(Origin::DebugApi, connect_request(EDGE))
        .await;
    assert!(refused.is_err(), "Edge policy refuses Connect");
    assert_eq!(rig.value(EDGE), planted, "policy: HKCU unchanged");
    rig.finish().await;
}

/// The replacement line reaches the person: a normal Reconnect returns it, and a declined profile's Reconnect returns
/// it together with the ask-again hint, in one press.
#[tokio::test]
async fn the_reconnect_returns_its_replacement_notice() {
    for (browser, profile) in [(CHROME, "chrome:Default"), (EDGE, "edge:Default")] {
        for declined in [false, true] {
            // Chrome's plain Connect goes on to launch the browser's extension install, which this harness cannot do
            // (it answers an error after the replacement); its notice is covered through the ask-again answer.
            if browser == CHROME && !declined {
                continue;
            }
            let rig = rig(&format!("elc-notice-{}-{declined}", &profile[..4])).await;
            rig.install(CHROME);
            rig.install(EDGE);
            let chrome = &rig.core.shared.chrome_control;
            chrome
                .owner
                .answering(|_, _| serde_json::json!({"unpaired": true, "applied": true}));
            if declined {
                chrome.owner.approvals.decline_for_test(profile);
            }
            rig.plant(browser);
            // Settings reads the card before its button can be pressed: that read confirms the offer.
            assert_eq!(
                rig.card(browser).1,
                Some(AddonAction::Reconnect),
                "{browser}"
            );
            let result = rig
                .core
                .chrome_control(Origin::Ui, connect_request(browser))
                .await;
            assert_eq!(rig.value(browser), rig.own(browser), "{browser} {declined}");
            let Ok(CommandResult::ChromeControl { hint, .. }) = result else {
                panic!("{browser} {declined}: the press answers");
            };
            let hint = hint.unwrap_or_default();
            assert!(
                hint.contains("Vibe Work replaced it"),
                "{browser} {declined}: {hint}"
            );
            assert_eq!(
                hint.contains("Check connection"),
                declined,
                "{browser}: {hint}"
            );
            rig.finish().await;
        }
    }
}
