//! A removed or declined profile pairs again only through a new native approval after the person's Connect, and the
//! native dialog names the asking profile when its folder is known.
//! Uses the real ask service and a controlled native presenter; no desktop or real browser.
use serde_json::json;
use std::sync::Arc;
use tokio::sync::mpsc;
use vw_gate::Confirmation;

use super::pairing_approval_tests::{ID, PROFILE, Presenter, notify, prompt, settle};

/// Remove a profile, then the person's Connect: a removed profile asks only after it (`pairing_removed_tests`).
/// Setup may stop early here; only the removal must succeed.
async fn remove_then_connect(core: &crate::Core, profile: &str) {
    core.chrome_control(
        crate::Origin::Ui,
        super::ChromeControlRequest::RemoveProfile {
            profile_id: profile.into(),
        },
    )
    .await
    .unwrap();
    let _ = core
        .chrome_control(crate::Origin::Ui, super::ChromeControlRequest::Connect {})
        .await;
}

#[tokio::test]
async fn an_explicitly_removed_profile_can_pair_again_only_after_a_new_native_approval() {
    let (send, mut receive) = mpsc::unbounded_channel();
    let core = crate::offline_core::start_with_confirmer(
        "pairing-removed-profile",
        |config, dir| {
            config.chrome_control.package = Some(dir.join("package"));
        },
        Presenter(send),
    )
    .await;
    core.shared.chrome_control.set_enabled(true).unwrap();
    let profile = format!("chrome:{PROFILE}");
    super::test_support::observe_status(
        &core.shared,
        &json!({"profiles":[{"profileId":profile,"connected":true}]}),
    );
    let calls = core
        .shared
        .chrome_control
        .owner
        .answering(|tool, _| match tool {
            "owner.profileUnpair" => json!({"unpaired":true}),
            "owner.pairing.approve" => json!({"approved":true}),
            _ => json!({"applied":true}),
        });
    remove_then_connect(&core, &profile).await;
    notify(&core, ID, "chrome");
    let (_, answer) = prompt(&mut receive).await;
    assert!(
        !calls
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, _)| tool == "owner.pairing.approve")
    );
    answer.send(Confirmation::Approved).unwrap();
    settle().await;
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|(tool, args)| tool == "owner.pairing.approve" && args["approved"] == true)
    );
    assert!(
        super::profiles::view(&core.shared)
            .iter()
            .any(|row| row.profile_id == profile && row.enabled)
    );
    core.shutdown().await;
}

// PREDICT (red before the change): the native dialog said "Connect Chrome to Vibe Work?" for every profile, so with a
// second profile pairing the person could not tell which one asked. When the asking identity's own UUID is found in
// one profile folder's extension storage, the dialog names that folder's profile as the browser's picker shows it.
#[tokio::test]
async fn the_native_pairing_dialog_names_the_profile_that_asks_when_its_folder_is_known() {
    let (send, mut receive) = mpsc::unbounded_channel();
    let core = crate::offline_core::start_with_confirmer(
        "pairing-named",
        |config, dir| config.chrome_control.package = Some(dir.join("package")),
        Presenter(send),
    )
    .await;
    core.shared.chrome_control.set_enabled(true).unwrap();
    let chrome = &core.shared.chrome_control;
    let data = chrome
        .config
        .user_home
        .as_ref()
        .unwrap()
        .join("named-browser-data");
    let folder = data.join("Profile 2");
    let extension = &chrome.config.extension_id;
    let storage = folder
        .join("IndexedDB")
        .join(format!("chrome-extension_{extension}_0"));
    std::fs::create_dir_all(folder.join("Extensions").join(extension).join("0.1.7_0")).unwrap();
    std::fs::create_dir_all(&storage).unwrap();
    std::fs::write(
        storage.join("WCHYFF2I4HCHMUPPZAC67CSVYI6DH5O5Q6INA6VYGXVHAVFYHNPQ"),
        format!("SQLite format 3\0\u{ff}\u{14}\"${PROFILE}"),
    )
    .unwrap();
    std::fs::write(
        data.join("Local State"),
        json!({"profile":{"info_cache":{"Profile 2":{"name":"Work"}}}}).to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(chrome.dir().unwrap()).unwrap();
    std::fs::write(
        chrome.dir().unwrap().join("setup.json"),
        json!({"files":[],"browsers":["Google Chrome"],"userData":[data]}).to_string(),
    )
    .unwrap();
    notify(&core, ID, "chrome");
    let (request, _answer) = prompt(&mut receive).await;
    assert_eq!(
        request.summary,
        "Connect Chrome profile \u{201c}Work\u{201d} to Vibe Work?\n\nChrome needs your approval. Choose Connect to allow this connection."
    );
    core.shutdown().await;
}

// PREDICT (red before the change): after the person answers "Not now", the helper keeps that answer for its request's
// life, so the extension's reconnects never ask again and the profile stays unpaired until Vibe Work restarts. The card
// offered no way back. Now the card says the profile waits after Not now and offers Connect; Connect makes the helper
// forget the answer for that unpaired identity (`owner.profileUnpair`, no setup), returns guidance as a hint, and the
// next request from the helper opens the dialog again. Nothing asks again without that click.
#[tokio::test]
async fn after_not_now_the_persons_connect_lets_the_profile_ask_again_without_a_restart() {
    let (send, mut receive) = mpsc::unbounded_channel();
    let core = crate::offline_core::start_with_confirmer(
        "pairing-not-now",
        |config, dir| {
            config.chrome_control.package = Some(dir.join("package"));
        },
        Presenter(send),
    )
    .await;
    core.shared.chrome_control.set_enabled(true).unwrap();
    let profile = format!("chrome:{PROFILE}");
    super::test_support::observe_status(
        &core.shared,
        &json!({"profiles":[{"profileId":profile,"connected":true}]}),
    );
    let calls = core
        .shared
        .chrome_control
        .owner
        .answering(|tool, _| match tool {
            "owner.profileUnpair" => json!({"unpaired":true}),
            "owner.pairing.approve" => json!({"approved":false}),
            _ => json!({"applied":true}),
        });
    remove_then_connect(&core, &profile).await;
    notify(&core, ID, "chrome");
    let (_, answer) = prompt(&mut receive).await;
    answer.send(Confirmation::Declined).unwrap();
    settle().await;
    calls.lock().unwrap().clear();
    let card = || {
        let mut view = super::addon::view(super::AddonState::Connecting, "");
        super::profile_reason::reconnecting(
            &core.shared,
            &mut view,
            true,
            super::agent_browser::Browser::Chrome,
        );
        view
    };
    let card = card();
    assert_eq!(
        card.action,
        Some(super::addon::AddonAction::Connect),
        "{card:?}"
    );
    assert!(
        card.step.as_deref().unwrap_or_default().contains("Not now"),
        "{card:?}"
    );
    let result = core
        .chrome_control(crate::Origin::Ui, super::ChromeControlRequest::Connect {})
        .await
        .unwrap();
    let crate::CommandResult::ChromeControl { hint, .. } = result else {
        panic!("Connect answers with the browser view");
    };
    assert!(
        hint.as_deref()
            .unwrap_or_default()
            .contains("Check connection"),
        "{hint:?}"
    );
    assert_eq!(
        *calls.lock().unwrap(),
        vec![(
            "owner.profileUnpair".into(),
            json!({"profileId":profile,"keepPin":true})
        )],
        "Connect only lets the helper ask again"
    );
    let card = {
        let mut view = super::addon::view(super::AddonState::Connecting, "");
        super::profile_reason::reconnecting(
            &core.shared,
            &mut view,
            true,
            super::agent_browser::Browser::Chrome,
        );
        view
    };
    assert!(
        !card.step.as_deref().unwrap_or_default().contains("Not now"),
        "{card:?}"
    );
    let next = "33333333-3333-4333-8333-333333333333";
    notify(&core, next, "chrome");
    let (request, answer) = prompt(&mut receive).await;
    assert!(request.summary.starts_with("Connect Chrome"));
    answer.send(Confirmation::Declined).unwrap();
    settle().await;
    assert!(
        receive.try_recv().is_err(),
        "no dialog without a new request"
    );
    core.shutdown().await;
}

async fn bounded<T>(step: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{step} timed out"))
}

/// The one pairing request sent after Connect (a fresh id, not the declined first request).
const NEXT_ID: &str = "33333333-3333-4333-8333-333333333333";

/// Waits for a settled owner after Connect, then returns the call log of the owner that now answers.
///
/// Connect restarts the owner. In this test the packaged helper is a dummy file, so the new owner never gets a pipe:
/// every failed launch clears all open requests (`Owner::clear_connection`, `owner_connection.rs` supervise loop)
/// and refuses work for a growing backoff. A request sent in that window is dropped on purpose. A real helper that
/// connects does not clear anything. To get that state without timing luck the restarting owner is stopped (it is
/// awaited, so no later clear can run) and the answering test owner takes its place, as before Connect.
async fn owner_ready_after_connect(
    core: &crate::Core,
) -> std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>> {
    let owner = &core.shared.chrome_control.owner;
    bounded("restarting owner stop", owner.stop()).await;
    assert!(!owner.is_running(), "the restarting owner must be gone");
    let calls = owner.answering(|tool, _| match tool {
        "owner.profileUnpair" => json!({"unpaired":true}),
        "owner.pairing.approve" => json!({"approved":false}),
        _ => json!({"applied":true}),
    });
    assert!(owner.is_running(), "the answering owner must be ready");
    calls
}

type PromptReceiver = mpsc::UnboundedReceiver<(
    vw_gate::ConfirmationRequest,
    tokio::sync::oneshot::Sender<Confirmation>,
)>;

async fn pairing_presented(
    core: &crate::Core,
    receive: &mut PromptReceiver,
    request_id: &str,
    step: &str,
) -> tokio::sync::oneshot::Sender<Confirmation> {
    notify(core, request_id, "chrome");
    // The profile lookup can use its full fallback deadline before the presenter receives the request.
    let (request, answer) = bounded(step, receive.recv())
        .await
        .expect("the native pairing presenter closed");
    assert_eq!(request.method, super::BROWSER_PAIRING_DIALOG_METHOD);
    answer
}

async fn owner_deleted_core(
    profile: &str,
) -> (Arc<vw_keys::KeyService>, crate::Core, PromptReceiver) {
    let name = "pairing-not-now-owner-deleted";
    let root = std::env::var_os("VW_TEST_ROOT")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join(format!("{name}-{}", std::process::id()));
    let keys = bounded(
        "memory keys",
        super::owner_credential_tests::memory_keys(&root),
    )
    .await;
    bounded("create owner", keys.create_chrome_owner())
        .await
        .unwrap();
    let (send, receive) = mpsc::unbounded_channel();
    let core = crate::offline_core::start_with_confirmer(
        name,
        |config, dir| {
            let package = dir.join("package");
            std::fs::create_dir_all(package.join("bin")).unwrap();
            std::fs::write(
                package.join("bin").join(super::setup::helper_name()),
                b"helper",
            )
            .unwrap();
            config.keys = Some(Arc::clone(&keys));
            config.chrome_control.package = Some(package);
            config.chrome_control.user_home = Some(dir.join("home"));
            config.chrome_control.macos = Some(false);
            config.chrome_control.launcher = Some(Arc::new(|_| Ok(())));
        },
        Presenter(send),
    )
    .await;
    let chrome = &core.shared.chrome_control;
    super::setup::install_for(
        &chrome.config,
        chrome.dir().unwrap(),
        &core.shared.instructions.own_home,
        "Google Chrome",
    )
    .unwrap();
    chrome.set_enabled(true).unwrap();
    super::test_support::observe_status(
        &core.shared,
        &json!({"profiles":[{"profileId":profile,"connected":true}]}),
    );
    (keys, core, receive)
}

/// A declined profile may still be remembered when the OS credential disappears.
/// The person's Connect must restore the missing credential before it returns an ask-again hint.
#[tokio::test]
async fn connect_after_not_now_restores_a_deleted_owner_credential() {
    let profile = format!("chrome:{PROFILE}");
    let (keys, core, mut receive) = owner_deleted_core(&profile).await;
    let chrome = &core.shared.chrome_control;
    let _calls = chrome.owner.answering(|tool, _| match tool {
        "owner.profileUnpair" => json!({"unpaired":true}),
        "owner.pairing.approve" => json!({"approved":false}),
        _ => json!({"applied":true}),
    });
    let answer = pairing_presented(&core, &mut receive, ID, "initial pairing").await;
    let mut events = core.subscribe(None);
    answer.send(Confirmation::Declined).unwrap();
    let declined = || {
        chrome
            .owner
            .approvals
            .declined_for(super::agent_browser::Browser::Chrome)
    };
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Some(event) = events.next().await {
                if matches!(event, crate::CoreEvent::ChromeControl { .. })
                    && declined().contains(&profile)
                {
                    return;
                }
            }
            panic!("Chrome Control events ended while waiting for Not now");
        })
        .await
        .is_ok(),
        "Chrome did not record Not now for {profile}"
    );
    assert_eq!(declined(), vec![profile.clone()]);
    chrome.owner.approvals.removed_by_person(&profile);
    bounded("delete owner", keys.delete_chrome_owner())
        .await
        .unwrap();
    assert!(
        bounded("read deleted owner", keys.chrome_owner())
            .await
            .unwrap()
            .is_none()
    );
    let _ = bounded(
        "Connect after Not now",
        core.chrome_control(crate::Origin::Ui, super::ChromeControlRequest::Connect {}),
    )
    .await
    .unwrap();
    assert!(
        bounded("read restored owner", keys.chrome_owner())
            .await
            .unwrap()
            .is_some(),
        "a person-initiated Connect must restore the missing browser credential even after Not now"
    );
    let _calls = owner_ready_after_connect(&core).await;
    // Exactly one request after the owner is ready: it must be presented once, with no second try.
    let answer = pairing_presented(&core, &mut receive, NEXT_ID, "pairing after Connect").await;
    answer.send(Confirmation::Declined).unwrap();
    settle().await;
    assert!(receive.try_recv().is_err(), "one request is presented once");
    bounded("core shutdown", core.shutdown()).await;
    bounded("keys shutdown", keys.shutdown()).await;
}
