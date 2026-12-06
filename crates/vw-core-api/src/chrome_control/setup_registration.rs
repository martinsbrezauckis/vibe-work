//! Verifies receipted Chrome/Edge host registrations against configured targets. Called by Connect,
//! helper refresh and status; a receipt never authorizes arbitrary paths or another installation's host.
use super::files;
use super::{
    ChromeControlConfig, HOST_NAME, Path, helper_name, home_of, manifest_for, manifest_path,
    read_receipt, targets,
};
use crate::chrome_control::extension_registry::{self, Native};

pub(super) fn repair(
    config: &ChromeControlConfig,
    state: &Path,
    browser: Option<&str>,
) -> Result<(), String> {
    repair_inner(config, state, browser, false)
}

/// Explicit Connect may reclaim a stale registration; passive status and refresh only repair owned entries.
pub(super) fn repair_for_connect(
    config: &ChromeControlConfig,
    state: &Path,
    browser: &str,
) -> Result<(), String> {
    repair_inner(config, state, Some(browser), true)
}

fn repair_inner(
    config: &ChromeControlConfig,
    state: &Path,
    browser: Option<&str>,
    connect: bool,
) -> Result<(), String> {
    super::selection::migrate(config, state)?;
    let Some(receipt) = read_receipt(config, state) else {
        return Ok(());
    };
    let helper = state.join("bin").join(helper_name());
    // A receipt without an installed copy cannot confer registration ownership.
    if !receipt.files.contains(&helper) {
        return Ok(());
    }
    check_helper(config, state)?;
    let home = home_of(config)?;
    let mut failure = None;
    for target in targets(&home, config) {
        if browser.is_some_and(|name| target.name != name)
            || !receipt.browsers.iter().any(|name| name == target.name)
            || !super::places::installed(config, target.name)
        {
            continue;
        }
        let expected = manifest_for(&helper, config, target.name);
        let result = (|| {
            let (path, key) = owned_registration(&receipt, &target, state)?;
            let replaced = if connect {
                super::prior::check_for_reconnect(config, &target, state)?
            } else {
                None
            };
            ensure_manifest_checked(
                config,
                &path,
                &expected,
                replaced
                    .as_ref()
                    .and_then(|prior| prior.manifest_bytes.as_deref()),
                !connect && target.name == "Mozilla Firefox",
            )?;
            if let Some(key) = key {
                replaced
                    .as_ref()
                    .map_or(Ok(()), super::prior::Stale::verify)?;
                extension_registry::host_replacing(
                    &key,
                    &super::windows_native_path(&path),
                    true,
                    replaced
                        .as_ref()
                        .and_then(|prior| prior.registry_value.as_deref()),
                    &Native,
                )?;
            }
            if let Some(replaced) = replaced {
                config.setup_notice.set(replaced.notice);
            }
            Ok(())
        })();
        let result = super::problem::finish(config, state, target.name, result);
        if let Err(error) = result {
            if !config.is_macos() {
                return Err(error);
            }
            failure.get_or_insert(error);
        }
    }
    failure.map_or(Ok(()), Err)
}

/// The host manifest path and registry key of `target` when the receipt lists both; otherwise this setup does not
/// own that registration. Shared by the repair itself and the question whether a Reconnect press could succeed.
fn owned_registration(
    receipt: &super::Receipt,
    target: &super::places::Target<'_>,
    state: &Path,
) -> Result<(std::path::PathBuf, Option<String>), String> {
    let path = target.hosts.as_ref().map_or_else(
        || manifest_path(state, target.name),
        |hosts| hosts.join(format!("{HOST_NAME}.json")),
    );
    if !receipt.files.contains(&path) {
        return Err("Browser helper registration is not owned by this setup".into());
    }
    let key = target.registry.map(|root| format!(r"{root}\{HOST_NAME}"));
    if key
        .as_ref()
        .is_some_and(|key| !receipt.registry_keys.contains(key))
    {
        return Err("Browser helper registration is not owned by this setup".into());
    }
    Ok((path, key))
}

/// Whether a Reconnect press for `target` would reach the registry check instead of being refused first, so a card
/// never offers a dead button. These are the conditions the press enforces before it judges the link:
/// - the receipt lists this browser (and it is selected), the installed helper copy is the packaged one and the
///   receipt owns the manifest and key ([`repair_for_connect`]);
/// - the receipt does not list it: the press adds the browser (`edge::register_browser`), which first repairs every
///   receipted browser, so another browser's own earlier link or foreign registration refuses it until that is
///   resolved (not on macOS, which isolates browsers);
/// - no receipt for this helper at all: only Firefox's Connect can replace the link (the first setup); the Chrome
///   and Edge cards say Connect there and never offer a replacement.
pub(super) fn reconnect_possible(
    config: &ChromeControlConfig,
    state: &Path,
    target: &super::places::Target<'_>,
) -> bool {
    let helper = state.join("bin").join(helper_name());
    match read_receipt(config, state).filter(|receipt| receipt.files.contains(&helper)) {
        Some(receipt) if receipt.browsers.iter().any(|name| name == target.name) => {
            super::selection::selected(config, state, &receipt, target.name)
                && super::places::installed(config, target.name)
                && check_helper(config, state).is_ok()
                && owned_registration(&receipt, target, state).is_ok()
        }
        Some(receipt) => {
            super::places::installed(config, target.name)
                && check_helper(config, state).is_ok()
                && (config.is_macos()
                    || receipt.browsers.iter().all(|other| {
                        matches!(
                            super::prior::inspect_status(config, other, state),
                            super::prior::InspectStatus::Ok
                        )
                    }))
        }
        None => {
            target.name == "Mozilla Firefox"
                && super::packaged_helper(config).is_ok()
                && super::places::installed(config, target.name)
        }
    }
}

/// Status may check our own helper without touching any browser registration.
pub(super) fn check_helper(config: &ChromeControlConfig, state: &Path) -> Result<(), String> {
    let helper = state.join("bin").join(helper_name());
    // A linked helper must not become reachable through a freshly repaired registration.
    if !files::plain_file(config, &helper).map_err(|e| super::problem::io_message(config, &e))? {
        return Err("Browser helper is missing".into());
    }
    // Chrome can start this copy without the app's launch guard. A receipt alone cannot vouch for its bytes.
    let (_, packaged) = super::packaged_helper(config)?;
    if !files::matches(config, &helper, &packaged)
        .map_err(|e| super::problem::io_message(config, &e))?
    {
        return Err(vw_vocabulary::texts::CHROME_PACKAGE_CHANGED.into());
    }
    Ok(())
}

/// Writes the host manifest. An existing one is replaced only when it names this installation's host and helper
/// path: the same path is the same installation, with or without a receipt (a receipt is gone once the app's data
/// was removed). One naming another path, or unreadable, is refused and left as it is.
pub(super) fn ensure_manifest(
    config: &ChromeControlConfig,
    path: &Path,
    expected: &[u8],
) -> Result<(), String> {
    ensure_manifest_over(config, path, expected, None)
}

/// [`ensure_manifest`], and also replaces a manifest whose bytes are exactly `stale`: one Connect found naming a
/// helper program that no longer exists. The write itself rechecks those bytes, so a manifest another setup
/// rewrote meanwhile is refused.
pub(super) fn ensure_manifest_over(
    config: &ChromeControlConfig,
    path: &Path,
    expected: &[u8],
    stale: Option<&[u8]>,
) -> Result<(), String> {
    ensure_manifest_checked(config, path, expected, stale, false)
}

fn ensure_manifest_checked(
    config: &ChromeControlConfig,
    path: &Path,
    expected: &[u8],
    stale: Option<&[u8]>,
    strict_extensions: bool,
) -> Result<(), String> {
    let before = files::read(config, path).map_err(|e| super::problem::io_message(config, &e))?;
    if let Some(bytes) = &before {
        if bytes == expected {
            return Ok(());
        }
        if stale != Some(bytes.as_slice()) {
            owned_manifest_checked(bytes, expected, strict_extensions)?;
        }
    }
    files::write(config, path, before.as_deref(), expected)
        .map_err(|e| super::problem::io_message(config, &e))
}

/// The host identity and helper path identify this installation, even when other manifest fields drift.
/// Passive Firefox repair (`strict_extensions`) also refuses a changed `allowed_extensions` list.
pub(super) fn owned_manifest(bytes: &[u8], expected: &[u8]) -> Result<(), String> {
    owned_manifest_checked(bytes, expected, false)
}

fn owned_manifest_checked(
    bytes: &[u8],
    expected: &[u8],
    strict_extensions: bool,
) -> Result<(), String> {
    let old: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "Browser helper registration is unrecognized")?;
    let new: serde_json::Value = serde_json::from_slice(expected).map_err(|e| e.to_string())?;
    if old["name"] != new["name"] || old["path"] != new["path"] {
        return Err("Browser helper is set up by another Vibe Work".into());
    }
    if strict_extensions && old["allowed_extensions"] != new["allowed_extensions"] {
        return Err("Browser helper is set up by another Vibe Work".into());
    }
    Ok(())
}
