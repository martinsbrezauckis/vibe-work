//! Owned Firefox window commands. Uses the checked helper and existing owner key; sharing setup is separate.
use super::{
    PairingState,
    commands::{invalid, view},
    setup,
};
use crate::{CommandResult, Core, CoreError};
use serde_json::json;

pub(super) const ABSENT: &str = vw_vocabulary::texts::FIREFOX_UNAVAILABLE;

struct RegistrationFacts {
    other_owner: bool,
    needs_repair: bool,
    foreign_error: Option<String>,
}

fn registration_facts(
    chrome: &super::ChromeControl,
    setup: &setup::ChromeSetupView,
) -> RegistrationFacts {
    let repair_required = setup.state == setup::SetupState::RepairRequired;
    // Inspect host registrations read-only on every OS (including macOS) so Settings and agent facts
    // never show Ready over another setup or silently overwrite changed Firefox extensions.
    let prior_status = if setup.package {
        chrome.dir().map_or(setup::PriorStatus::Ok, |state| {
            setup::inspect_prior_status(&chrome.config, "Mozilla Firefox", state)
        })
    } else {
        setup::PriorStatus::Ok
    };
    let registered = setup::registered(&chrome.config, chrome.dir(), "Mozilla Firefox");
    let (changed_extensions, foreign_error) = match prior_status {
        setup::PriorStatus::Ok => (false, None),
        setup::PriorStatus::ChangedExtensions(_) if registered => (true, None),
        setup::PriorStatus::ChangedExtensions(msg) | setup::PriorStatus::Foreign(msg) => {
            (false, Some(msg))
        }
    };
    RegistrationFacts {
        other_owner: setup.package && chrome.config.linked_earlier.offered("Mozilla Firefox"),
        needs_repair: repair_required || changed_extensions,
        foreign_error,
    }
}

pub(super) fn setup_view(shared: &crate::core::Shared) -> Option<Box<setup::ChromeSetupView>> {
    cfg!(feature = "your-firefox").then(|| {
        let chrome = &shared.chrome_control;
        let mut setup = setup::view_for(
            &chrome.config,
            chrome.dir(),
            &shared.instructions.own_home,
            "Mozilla Firefox",
        );
        let access_blocked = setup
            .addon
            .as_ref()
            .is_some_and(|addon| addon.state == super::AddonState::AccessBlocked);
        let reg = registration_facts(chrome, &setup);
        let foreign_registration =
            !reg.other_owner && (reg.foreign_error.is_some() || reg.needs_repair);
        let pairing = chrome
            .owner
            .firefox_pairing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        setup.pairing_state = match pairing.0 {
            _ if access_blocked => PairingState::Blocked,
            _ if reg.other_owner => PairingState::OtherOwner,
            PairingState::WindowOpen => PairingState::WindowOpen,
            _ if foreign_registration => PairingState::Disconnected,
            PairingState::WindowClosed
            | PairingState::NotInstalled
            | PairingState::Connecting
            | PairingState::BrowserOutdated
            | PairingState::Blocked => pairing.0,
            _ if executable().is_some() => PairingState::WindowClosed,
            _ => PairingState::NotInstalled,
        };
        let credential_missing = chrome
            .owner
            .credential_missing
            .load(std::sync::atomic::Ordering::SeqCst);
        // A closed window with no browser credential is not Ready: the first agent open would be refused.
        if credential_missing && setup.pairing_state == PairingState::WindowClosed {
            setup.pairing_state = PairingState::Disconnected;
        }
        let facts = if access_blocked {
            setup.addon.clone().unwrap_or_else(|| {
                super::addon::view_for(super::AddonState::AccessBlocked, "", FIREFOX)
            })
        } else if let Some(refusal) = reg.foreign_error.filter(|_| {
            !reg.other_owner
                && setup.pairing_state != PairingState::WindowOpen
                && setup.package
                && chrome.firefox_enabled()
        }) {
            super::AddonView {
                state: super::AddonState::NotConnected,
                label: "Not connected".into(),
                instruction: refusal,
                action: None,
                extension_version: None,
                step: None,
            }
        } else if setup.pairing_state != PairingState::WindowOpen
            && setup.package
            && chrome.firefox_enabled()
            && !reg.other_owner
            && reg.needs_repair
        {
            super::addon::view_for(super::AddonState::HelperSetupRequired, "", FIREFOX)
        } else {
            state_view(
                setup.pairing_state,
                chrome.firefox_enabled(),
                setup.package,
                credential_missing,
            )
        };
        setup.pairing.clone_from(&facts.label);
        setup.addon = Some(facts);
        setup.state = if setup.pairing_state == PairingState::WindowOpen {
            setup::SetupState::ExtensionAdded
        } else {
            setup::SetupState::NotSetUp
        };
        setup.store_url.clear();
        setup.store_review = false;
        setup.fingerprint.clone_from(
            &chrome
                .owner
                .firefox_share_pairing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .1,
        );
        setup.states = None;
        Box::new(setup)
    })
}
pub(super) fn executable() -> Option<std::path::PathBuf> {
    let mut paths = Vec::new();
    if cfg!(target_os = "macos") {
        paths.push(std::path::PathBuf::from(
            "/Applications/Firefox.app/Contents/MacOS/firefox",
        ));
        if let Some(home) = std::env::var_os("HOME") {
            paths.push(
                std::path::PathBuf::from(home)
                    .join("Applications/Firefox.app/Contents/MacOS/firefox"),
            );
        }
    }
    if cfg!(windows) {
        for key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(key) {
                paths.push(std::path::PathBuf::from(root).join("Mozilla Firefox/firefox.exe"));
            }
        }
    }
    if let Some(value) = std::env::var_os("PATH") {
        paths.extend(
            std::env::split_paths(&value)
                .filter(|p| p.is_absolute())
                .map(|p| {
                    p.join(if cfg!(windows) {
                        "firefox.exe"
                    } else {
                        "firefox"
                    })
                }),
        );
    }
    paths.into_iter().find(|p| p.is_file())
}
use super::agent_browser::Browser::Firefox as FIREFOX;
use super::setup::owner_read_text;

impl Core {
    pub(super) async fn firefox_window(&self, open: bool) -> Result<CommandResult, CoreError> {
        window(&self.shared, open).await
    }
}

fn pairing(chrome: &super::ChromeControl) -> PairingState {
    chrome
        .owner
        .firefox_pairing
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .0
}

/// The Settings command and the checked session-open path use the same owned-window startup.
pub(super) async fn window(
    shared: &std::sync::Arc<crate::core::Shared>,
    open: bool,
) -> Result<CommandResult, CoreError> {
    if !cfg!(feature = "your-firefox") {
        return Err(invalid(ABSENT));
    }
    let chrome = &shared.chrome_control;
    let _held = chrome.lifecycle.lock().await;
    if open && !chrome.firefox_enabled() {
        return Err(invalid(&super::agent_browser::Browser::Firefox.words(
            "{yourBrowser} is off. Turn it on in Settings > Browser > {yourBrowser}.",
        )));
    }
    if open {
        setup::packaged_helper(&chrome.config).map_err(|e| invalid(&e))?;
        let state = chrome
            .dir()
            .ok_or_else(|| invalid(vw_vocabulary::texts::CHROME_NO_APP_FOLDER))?;
        let keys = shared
            .config
            .keys
            .as_ref()
            .ok_or_else(|| invalid(vw_vocabulary::texts::CHROME_NEEDS_KEYRING))?;
        let secret = keys
            .chrome_owner()
            .await
            .map_err(|e| invalid(&owner_read_text(FIREFOX, &e)))?;
        if secret.is_none() {
            // Remember it, so the card and the agent's status say Connect instead of Ready.
            chrome
                .owner
                .credential_missing
                .store(true, std::sync::atomic::Ordering::SeqCst);
            shared.emit(crate::CoreEvent::ChromeControl { view: view(shared) });
            return Err(invalid(
                "Vibe Work's browser credential is missing. Connect Firefox in Settings > Browser first.",
            ));
        }
        std::fs::create_dir_all(state)
            .map_err(|_| invalid("The Firefox connection could not be saved."))?;
        std::fs::write(state.join("firefox-window"), b"enabled\n")
            .map_err(|_| invalid("The Firefox connection could not be saved."))?;
        super::start_owner(shared).await;
    }
    // A failed close says nothing about whether the child is gone: it keeps this last observed state.
    let before = pairing(chrome);
    if open && before != PairingState::WindowOpen {
        *chrome
            .owner
            .firefox_pairing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (PairingState::Connecting, None);
        shared.emit(crate::CoreEvent::ChromeControl { view: view(shared) });
    }
    let answer = chrome
        .owner
        .call(
            "chrome_status",
            json!({"_firefoxWindow":if open {"open"} else {"close"}}),
        )
        .await;
    let data = &answer.value()["structuredContent"];
    let state = data["firefoxWindow"]
        .as_str()
        .and_then(PairingState::firefox_window);
    if let Some(state) = state {
        *chrome
            .owner
            .firefox_pairing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (state, None);
    } else {
        let state = if open {
            match data["error"]["code"].as_str() {
                Some("BROWSER_NOT_INSTALLED") => PairingState::NotInstalled,
                Some("BROWSER_OUTDATED") => PairingState::BrowserOutdated,
                _ => PairingState::WindowClosed,
            }
        } else {
            before
        };
        *chrome
            .owner
            .firefox_pairing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (state, None);
        shared.emit(crate::CoreEvent::ChromeControl { view: view(shared) });
        let fallback = format!(
            "{} Firefox could not start. Check chrome_status, then try a new browser session. Ask the user to restart Vibe Work if it remains unavailable.",
            vw_vocabulary::texts::FIREFOX_NOT_CONNECTED
        );
        return Err(invalid(
            data["error"]["message"].as_str().unwrap_or(&fallback),
        ));
    }
    let view = view(shared);
    shared.emit(crate::CoreEvent::ChromeControl { view: view.clone() });
    Ok(CommandResult::ChromeControl {
        view,
        offer: None,
        hint: None,
    })
}

/// Firefox's card and agent facts share one diagnosis and name the actual window controls.
pub(super) fn addon(shared: &crate::core::Shared) -> super::AddonView {
    setup_view(shared)
        .and_then(|v| v.addon)
        .unwrap_or_else(|| state_view(PairingState::Unknown, false, false, false))
}
fn state_view(
    state: PairingState,
    enabled: bool,
    package: bool,
    credential_missing: bool,
) -> super::AddonView {
    use super::AddonState as A;
    // Unavailable (not compiled in, or no package) outranks Off, as in addon::state and safari::diagnose.
    let (state, label, instruction) = if (!package && state != PairingState::WindowOpen)
        || !cfg!(feature = "your-firefox")
    {
        (
            A::Unavailable,
            "Unavailable",
            super::browser_text::UNAVAILABLE,
        )
    } else if !enabled {
        (A::SwitchedOff, "Off", super::browser_text::SWITCHED_OFF)
    } else if state == PairingState::NotInstalled {
        (
            A::ChromeMissing,
            "Not installed",
            "Firefox is missing. Ask the user to install Firefox, then open a new browser session with profileId firefox:agent.",
        )
    } else {
        match state {
            PairingState::WindowOpen => (
                A::Connected,
                "Window open",
                "The owned Firefox window is ready. Use chrome_session with profileId firefox:agent to open this chat's session; use chrome_status for its supported actions.",
            ),
            PairingState::Connecting => (
                A::Connecting,
                "Starting",
                "The owned Firefox window is starting. Wait, then check chrome_status for its connection state.",
            ),
            PairingState::BrowserOutdated => (
                A::UpdateNeeded,
                "Update Firefox",
                "Firefox is older than the supported version. Ask the user to update Firefox to version 159 or later, then open a new browser session with profileId firefox:agent.",
            ),
            PairingState::Blocked => (
                A::Unavailable,
                "Blocked by your organization",
                "The user's organization blocks this Firefox connection. Ask the user to contact their administrator.",
            ),
            PairingState::OtherOwner => {
                return super::addon::view_for(A::OtherOwner, "", FIREFOX);
            }
            // The person's Connect creates the credential; opening the owned window never does.
            _ if credential_missing => (
                A::OwnerCredentialMissing,
                "Connect needed",
                "Vibe Work's browser credential is missing, so Firefox cannot open yet. Ask the user to connect Firefox in Settings > Browser (Connect), then open a new browser session with profileId firefox:agent.",
            ),
            PairingState::Disconnected => (
                A::NotConnected,
                "Not connected",
                "Firefox is not connected to Vibe Work.",
            ),
            _ => (
                A::ChromeClosed,
                "Ready",
                "Use chrome_session with profileId firefox:agent to open this chat's owned Firefox window automatically. A previous closed window's browser session has ended; open a new session. Do not start Firefox with process or shell tools.",
            ),
        }
    };
    let action = (state == A::OwnerCredentialMissing).then_some(super::addon::AddonAction::Connect);
    super::AddonView {
        state,
        label: label.into(),
        instruction: super::agent_browser::Browser::Firefox.words(instruction),
        action,
        extension_version: None,
        step: None,
    }
}

#[cfg(all(test, feature = "your-firefox"))]
#[path = "firefox_commands_tests.rs"]
mod tests;

#[cfg(all(test, feature = "your-firefox"))]
#[path = "firefox_credential_tests.rs"]
mod credential_tests;

#[cfg(all(test, feature = "your-firefox"))]
#[path = "firefox_reconnect_tests.rs"]
mod reconnect_tests;
