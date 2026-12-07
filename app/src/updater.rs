//! Update wiring: registers `tauri-plugin-updater` only for a build whose config carries an
//! accepted update channel (`vw_host::updates::channel`: pubkey, https or test-only loopback endpoints,
//! `requireSignedVersion`), and hands the plugin to the host's update flow (`vw_host::update_flow`), which owns
//! the policy: notify, download, then ask. This file is the Tauri side only:
//! - [`PluginBackend`]: check / download / install with the plugin's `Update`; the package address the
//!   announcement names and every redirect hop of an updater request must be one of the channel's package origins
//!   (`vw_host::update_origin`) before the request is sent, otherwise nothing is requested and the download fails
//!   with the plain refusal;
//! - [`AppHooks`]: the OS notification and the relaunch after an install (core shut down first);
//! - Windows: the installer copies earlier updates left in the temp folder are removed a while after start;
//! - [`UpdatesHandle`]: the manager as Tauri state for the commands;
//! - [`VibeSlot`]: the run's Vibe installer, so the same check also reads the signed supported-Vibe
//!   manifest (`vibe-support.json` next to `latest.json`, verified with the same `pubkey`);
//! - the system check: the manifest entry of this platform may name the oldest system the package runs on
//!   (`minimumSystemVersion` for macOS and the Windows build, `minimumGlibc` for the C library on Linux); on an older
//!   system the offer carries that finding and the flow never downloads it (`vw_host::update_os`). An absent
//!   minimum imposes no restriction; a present unreadable minimum fails the check before download.
//!
//! Depends on: tauri, tauri-plugin-updater, vw-host (`update_flow`, `updates`), vw-platform (notification).
//! Called by: `lib.rs` (plugin registration, setup), `commands.rs` (the `update_*` commands).
//! Invariants: a build without an accepted channel never registers the plugin, creates no manager and makes no
//! update request; development builds never check; the plugin's `install` is reachable only through the flow's
//! consent-checked `install` (this file has no other caller of it).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterExt};
use vw_host::HostHandle;
use vw_host::update_flow::{
    BoxFuture, InstallMode, Offer, Progress, UpdateBackend, UpdateConfig, UpdateHooks,
    UpdateManager, UpdateNotice,
};
use vw_host::update_origin::{OriginRefused, PackageOrigins, REFUSED, is_refusal};
use vw_host::updates::{UpdatesOff, channel};
use vw_platform::{NotificationRequest, Notifier};

#[cfg(test)]
mod origin_tests;
#[cfg(test)]
mod selection_tests;

/// How long after start the check runs (the window and Vibe come first).
const CHECK_DELAY: Duration = Duration::from_secs(15);

/// Shown by the existing failed-check phase when startup has not established the update route.
const ROUTE_NOT_READY: &str = "The update check is waiting for the network route to be ready. Check Settings > Network and try again.";

/// Most redirect hops an updater request follows (reqwest's own default).
const MAX_REDIRECTS: usize = 10;

/// The run's Vibe installer (set by the startup when it builds the product launch), for the Vibe update check that
/// runs with every app update check. Empty in development builds (they start their own server).
#[derive(Default)]
pub struct VibeSlot(pub OnceLock<vw_vibe_install::VibeInstaller>);

/// The update manager as Tauri state; empty in a build without an update channel.
#[derive(Default)]
pub struct UpdatesHandle(OnceLock<UpdateManager>);

impl UpdatesHandle {
    /// The manager, when this build has an update channel and the app has started.
    pub fn get(&self) -> Option<&UpdateManager> {
        self.0.get()
    }
}

/// Why this build makes no update check although it carries an update channel: the channel was refused
/// (`vw_host::updates::UpdatesOff::Invalid`). `None` for a build without a channel (development builds) and for an
/// accepted one. Settings shows it after "Update checks are off: ", so a refused channel is never silent.
#[derive(Default)]
pub struct UpdatesRefused(pub Option<String>);

/// [`UpdatesRefused`] for the build's `plugins.updater` value.
#[must_use]
pub fn refusal(updater: Option<&serde_json::Value>) -> UpdatesRefused {
    match channel(updater) {
        // The release-server rule in the person's words; the log keeps the rule's own line.
        Err(UpdatesOff::Invalid(reason)) if reason == vw_host::updates::ENDPOINT_NOT_RELEASE => {
            UpdatesRefused(Some(
                "this copy's update address is not Vibe Work's release server".to_owned(),
            ))
        }
        Err(error @ UpdatesOff::Invalid(_)) => UpdatesRefused(Some(error.to_string())),
        Ok(_) | Err(UpdatesOff::NotConfigured) => UpdatesRefused(None),
    }
}

/// The plugin, when this build's config has an accepted update channel; otherwise `None` and the reason
/// is logged.
pub fn plugin_if_configured<R: Runtime>(
    config: &tauri::Config,
) -> Option<tauri::plugin::TauriPlugin<R, tauri_plugin_updater::Config>> {
    match channel(config.plugins.0.get("updater")) {
        Ok(channel) => {
            tracing::info!(endpoints = channel.endpoints.len(), "update channel on");
            Some(tauri_plugin_updater::Builder::new().build())
        }
        Err(UpdatesOff::NotConfigured) => {
            tracing::info!("update checks off: no update channel in this build");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "update checks off");
            None
        }
    }
}

/// Creates the manager for this run, stores it in `handle` and, in a user build, schedules the check after
/// start and every 24 hours. Called from `setup` when [`plugin_if_configured`] returned a plugin.
pub fn start<R: Runtime>(
    app: &AppHandle<R>,
    handle: &UpdatesHandle,
    data_dir: PathBuf,
    dev_build: bool,
) {
    let Some(pubkey) = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|c| c.get("pubkey"))
        .and_then(|k| k.as_str())
        .map(str::to_owned)
    else {
        return;
    };
    let bundle = tauri::utils::platform::bundle_type().map(|b| b.to_string());
    let exe = std::env::current_exe().ok();
    #[cfg(target_os = "macos")]
    let mode = {
        let macos = vw_platform::macos_app_location::facts(exe.as_deref()).map(|f| {
            vw_host::update_flow::MacosLocationFacts {
                translocated: f.translocated,
                read_only_fs: f.read_only_fs,
            }
        });
        InstallMode::for_running_app_with(
            bundle.as_deref(),
            std::env::consts::OS,
            exe.as_deref(),
            macos,
        )
    };
    #[cfg(not(target_os = "macos"))]
    let mode =
        InstallMode::for_running_app(bundle.as_deref(), std::env::consts::OS, exe.as_deref());
    tracing::info!(?bundle, ?mode, "update install mode");
    let manager = UpdateManager::new(
        UpdateConfig {
            current: app.package_info().version.to_string(),
            pubkey,
            mode,
            data_dir,
        },
        Arc::new(PluginBackend {
            app: app.clone(),
            cached: Arc::new(Mutex::new(None)),
            origins: Arc::new(PackageOrigins::for_channel(
                app.config().plugins.0.get("updater"),
            )),
        }),
        Arc::new(AppHooks { app: app.clone() }),
    );
    attach_vibe_check(app, &manager);
    // The automatic check waits for the route's verification (a slow guest takes longer than `CHECK_DELAY`); the
    // check itself still asks `update_route_ready`, so nothing passes the gate.
    manager.set_route_gate(Arc::new(vw_mistral::network::update_route_ready));
    if !dev_build {
        manager.spawn_check(&tauri::async_runtime::handle().inner().clone(), CHECK_DELAY);
        #[cfg(windows)]
        remove_installer_copies_later(app);
    }
    let _ = handle.0.set(manager);
}

/// Windows: the updater keeps the installer it ran in the temp folder (it runs after the app exits); a while after
/// start, when that installer has long finished, the copies for this version and older ones go
/// (`vw_host::update_leftovers`). Off the async workers: it is file work.
#[cfg(windows)]
fn remove_installer_copies_later<R: Runtime>(app: &AppHandle<R>) {
    let name = app.package_info().name.clone();
    let running = app.package_info().version.to_string();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(CHECK_DELAY).await;
        let removed = tokio::task::spawn_blocking(move || {
            vw_host::update_leftovers::remove_installer_copies(
                &std::env::temp_dir(),
                &name,
                &running,
            )
        })
        .await
        .unwrap_or_default();
        if !removed.is_empty() {
            tracing::info!(
                folders = removed.len(),
                "update: removed the installer copies of earlier updates"
            );
        }
    });
}

/// Every update check also checks the signed supported-Vibe manifest next to `latest.json` (same channel,
/// same `pubkey`); no other network. Nothing is attached when the channel has no fixed folder for it.
fn attach_vibe_check<R: Runtime>(app: &AppHandle<R>, manager: &UpdateManager) {
    let config = app.config().plugins.0.get("updater").cloned();
    let Ok(channel) = channel(config.as_ref()) else {
        return;
    };
    let pubkey = config
        .as_ref()
        .and_then(|c| c.get("pubkey"))
        .and_then(|k| k.as_str())
        .unwrap_or_default()
        .to_owned();
    let Some(manifest_url) = channel.sibling(vw_vibe_install::support::MANIFEST_FILE) else {
        tracing::info!("no fixed channel folder: the Vibe update check is off");
        return;
    };
    let support = vw_vibe_install::SupportConfig {
        manifest_url: manifest_url.to_string(),
        pubkey,
        app_version: app.package_info().version.to_string(),
        target: vw_vibe_install::this_target(),
        guarded: vw_vibe_install::guarded_vibe_versions(),
    };
    let app = app.clone();
    manager.set_companion_check(Arc::new(move || {
        let app = app.clone();
        let support = support.clone();
        Box::pin(async move {
            if !vw_mistral::network::update_route_ready() {
                tracing::info!("Vibe update check: waiting for the network route");
                return;
            }
            let installer = app.try_state::<VibeSlot>().and_then(|s| s.0.get().cloned());
            if let Some(installer) = installer
                && let Err(error) = installer.check_support(&support).await
            {
                tracing::info!(%error, "Vibe update check: no offer");
            }
        })
    }));
}

/// The updater plugin as the flow's backend. Keeps the last `Update` the plugin returned: the flow downloads and
/// installs exactly that announcement (same version and signature), or checks again.
struct PluginBackend<R: Runtime> {
    app: AppHandle<R>,
    cached: Arc<Mutex<Option<Update>>>,
    /// Where this channel's updater requests may go (the release hosts, or a test channel's own loopback origin).
    origins: Arc<PackageOrigins>,
}

fn matches_offer(update: &Update, offer: &Offer) -> bool {
    update.version == offer.version && update.signature == offer.signature
}

fn offer_of(update: &Update) -> Result<Offer, String> {
    let os_too_old = os_too_old(update).map_err(|error| {
        format!(
            "the update announcement for version {} has {error}; nothing was downloaded",
            update.version
        )
    })?;
    Ok(Offer {
        version: update.version.clone(),
        notes: update.body.clone(),
        signature: update.signature.clone(),
        // No link from the manifest: the "Open release page" button goes to the official repository's tag for this
        // version (`vw_host::update_flow::release_page_for`).
        os_too_old,
    })
}

/// Reads the dynamic entry or the same installer-specific, then plain target key as the plugin.
/// Requires exactly one package binding by URL and signature. Preserves present minimums of any type for the
/// host to validate; `None` only when the selected entry has no such field.
fn entry_minimum<'a>(
    raw: &'a serde_json::Value,
    download_url: &tauri::Url,
    signature: &str,
    target: &str,
    installer: Option<&str>,
    field: &str,
) -> Result<Option<&'a serde_json::Value>, String> {
    let matches_package = |entry: &serde_json::Value| {
        entry.get("signature").and_then(serde_json::Value::as_str) == Some(signature)
            && entry
                .get("url")
                .and_then(serde_json::Value::as_str)
                .and_then(|text| tauri::Url::parse(text).ok())
                .is_some_and(|url| url == *download_url)
    };
    // The plugin prefers a static response when `platforms` is present and non-null.
    let Some(platforms) = raw.get("platforms").filter(|value| !value.is_null()) else {
        return if matches_package(raw) {
            Ok(raw.get(field))
        } else {
            Err("no matching package entry".into())
        };
    };
    let platforms = platforms.as_object().ok_or("unreadable package entries")?;
    let entry = installer
        .and_then(|installer| platforms.get(&format!("{target}-{installer}")))
        .or_else(|| platforms.get(target))
        .filter(|entry| matches_package(entry))
        .ok_or("no matching package entry")?;
    if platforms
        .values()
        .filter(|entry| matches_package(entry))
        .count()
        != 1
    {
        return Err("ambiguous package entries".into());
    }
    Ok(entry.get(field))
}

/// Development builds only: `VW_DEV_SYSTEM_VERSION=<version>` (`13.6.1`) is what the update check takes as this
/// computer's macOS or Windows version, so a test on a current Mac shows what an app on an older macOS does with
/// an announcement that needs a newer one (no Mac on macOS 11-13 exists for the tests). Release builds never read it.
fn dev_system_version() -> Option<String> {
    crate::startup::DEV_BUILD
        .then(|| std::env::var("VW_DEV_SYSTEM_VERSION").ok())
        .flatten()
        .filter(|version| !version.is_empty())
}

/// This computer's system as the update check compares it: its name, the manifest field it reads, and its value
/// (`None` when it cannot be read: a valid minimum then imposes no restriction). Linux: running glibc; macOS and
/// Windows: the system version (`minimumSystemVersion`), or [`dev_system_version`] in a development build.
fn this_system() -> (&'static str, &'static str, Option<String>) {
    this_system_with(dev_system_version())
}

fn this_system_with(dev_version: Option<String>) -> (&'static str, &'static str, Option<String>) {
    if cfg!(target_os = "linux") {
        return (
            "Linux",
            vw_host::update_os::MINIMUM_GLIBC,
            vw_platform::glibc_version(),
        );
    }
    match vw_platform::system_version() {
        Some((os, version)) => (
            os,
            vw_host::update_os::minimum_field(os),
            Some(dev_version.unwrap_or(version)),
        ),
        None => (
            "this system",
            vw_host::update_os::MINIMUM_SYSTEM_VERSION,
            None,
        ),
    }
}

/// This computer's system against the announced package's minimum, read before anything is downloaded.
fn os_too_old(update: &Update) -> Result<Option<vw_host::update_os::OsTooOld>, String> {
    let (os, field, current) = this_system();
    // The builder uses the plugin's default target and installer selection.
    let target = tauri_plugin_updater::target().ok_or("no package target")?;
    let installer = tauri::utils::platform::bundle_type().map(|bundle| bundle.to_string());
    let minimum = entry_minimum(
        &update.raw_json,
        &update.download_url,
        &update.signature,
        &target,
        installer.as_deref(),
        field,
    )?;
    let found = vw_host::update_os::check_minimum(os, current.as_deref(), minimum)?;
    tracing::info!(%os, %field, ?minimum, current = ?current, too_old = found.is_some(), "update: system check");
    Ok(found)
}

/// The redirect policy of every updater request: a hop outside `origins` ends the request with [`OriginRefused`]
/// before that hop is requested; at most [`MAX_REDIRECTS`] hops.
fn redirect_policy(origins: Arc<PackageOrigins>) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if !origins.allows(attempt.url()) {
            tracing::warn!(
                host = attempt.url().host_str().unwrap_or_default(),
                "update: a redirect outside the release hosts was refused; it was not requested"
            );
            attempt.error(OriginRefused)
        } else if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    })
}

/// A plugin failure in plain words, including the shared diagnosis for a failed proxy connection.
fn plain(error: &tauri_plugin_updater::Error) -> String {
    if is_refusal(error) {
        REFUSED.to_owned()
    } else if let tauri_plugin_updater::Error::Reqwest(error) = error
        && vw_mistral::network::proxy_dial_failed(error)
    {
        vw_mistral::network::PROXY_UNREACHABLE_REASON.to_owned()
    } else {
        error.to_string()
    }
}

/// The updater, with the core shut down before a Windows installer takes the process (the plugin runs
/// `on_before_exit` only there; on Linux and macOS the flow's `restart` hook does the shutdown). Its client follows
/// redirects only inside `origins` (the plugin builds the client for the check and again for the download from
/// this configuration; the `Update` a check returns keeps it).
fn build_updater<R: Runtime>(
    app: &AppHandle<R>,
    origins: &Arc<PackageOrigins>,
) -> Result<tauri_plugin_updater::Updater, String> {
    require_update_route()?;
    let exit_app = app.clone();
    let origins = origins.clone();
    app.updater_builder()
        // The proxy and certificates saved in Settings > Network. An automatic native route uses the key service's
        // relay; every update socket rechecks the verified choice before connecting.
        .configure_client(move |builder| {
            vw_mistral::network::current()
                .apply_update(builder)
                .redirect(redirect_policy(origins.clone()))
        })
        .on_before_exit(move || {
            shut_down_core(&exit_app);
            exit_app.cleanup_before_exit();
        })
        .build()
        .map_err(|e| e.to_string())
}

fn require_update_route() -> Result<(), String> {
    if vw_mistral::network::update_route_ready() {
        Ok(())
    } else {
        Err(ROUTE_NOT_READY.to_owned())
    }
}

fn shut_down_core<R: Runtime>(app: &AppHandle<R>) {
    if let Some(host) = app.state::<HostHandle>().try_get() {
        host.shutdown_at_exit(
            tauri::async_runtime::handle().inner(),
            vw_host::exit::EXIT_LIMIT,
        );
    }
}

impl<R: Runtime> UpdateBackend for PluginBackend<R> {
    fn check(&self) -> BoxFuture<Result<Option<Offer>, String>> {
        let app = self.app.clone();
        let cached = self.cached.clone();
        let origins = self.origins.clone();
        Box::pin(async move {
            let found = build_updater(&app, &origins)?
                .check()
                .await
                .map_err(|e| plain(&e))?;
            let offer = found.as_ref().map(offer_of).transpose()?;
            *cached.lock().unwrap_or_else(PoisonError::into_inner) = found;
            Ok(offer)
        })
    }

    fn download(&self, offer: Offer, progress: Progress) -> BoxFuture<Result<Vec<u8>, String>> {
        let cached = self.cached.clone();
        let origins = self.origins.clone();
        Box::pin(async move {
            require_update_route()?;
            let update = cached
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .filter(|update| matches_offer(update, &offer))
                .ok_or("the update server's announcement changed; check again")?;
            // The announcement is not signed as a whole: its package address is checked before any request.
            if !origins.allows(&update.download_url) {
                tracing::warn!(
                    host = update.download_url.host_str().unwrap_or_default(),
                    scheme = update.download_url.scheme(),
                    "update: the package address is outside the release hosts; nothing was requested"
                );
                return Err(REFUSED.to_owned());
            }
            let received = Mutex::new(0_u64);
            update
                .download(
                    |chunk, total| {
                        let mut so_far = received.lock().unwrap_or_else(PoisonError::into_inner);
                        *so_far += chunk as u64;
                        progress(*so_far, total);
                    },
                    || {},
                )
                .await
                .map_err(|e| plain(&e))
        })
    }

    fn install(&self, offer: Offer, package: Vec<u8>) -> BoxFuture<Result<(), String>> {
        let app = self.app.clone();
        let cached = self.cached.clone();
        let origins = self.origins.clone();
        Box::pin(async move {
            // After a restart the plugin's `Update` is gone: ask the server again and require the same
            // announcement (the package on disk was verified for exactly this version and signature).
            let held = cached
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .filter(|update| matches_offer(update, &offer));
            let update = match held {
                Some(update) => update,
                None => build_updater(&app, &origins)?
                    .check()
                    .await
                    .map_err(|e| plain(&e))?
                    .filter(|update| matches_offer(update, &offer))
                    .ok_or("the update server no longer offers this version; check again")?,
            };
            // The installer may exit the process (Windows) or block on file work: not on the async workers.
            tokio::task::spawn_blocking(move || {
                // The AppImage install backs up the running image under the user cache folder when the temp
                // folder is on another disk, and fails when that folder is missing.
                #[cfg(target_os = "linux")]
                vw_host::update_appimage::ensure_cache_dir(
                    std::env::var_os("XDG_CACHE_HOME").as_deref(),
                    std::env::home_dir().as_deref(),
                )
                .map_err(|e| format!("the cache folder for the update could not be made: {e}"))?;
                update.install(&package).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }
}

/// OS notification and relaunch.
struct AppHooks<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> UpdateHooks for AppHooks<R> {
    fn notify(&self, notice: UpdateNotice) {
        let (title, body) = notice.text();
        let notifier = crate::notifications::notifier(&self.app, true);
        let app = self.app.clone();
        if let Err(error) = notifier.show(
            NotificationRequest { title, body },
            Box::new(move || {
                let _ = crate::tray::reveal_main_window(&app);
                if let Some(host) = app
                    .try_state::<HostHandle>()
                    .and_then(|handle| handle.try_get())
                {
                    host.open_updates();
                }
            }),
        ) {
            tracing::info!(%error, "update notification not shown");
        }
    }

    fn restart(&self) -> BoxFuture<()> {
        let app = self.app.clone();
        Box::pin(async move {
            if let Some(host) = app.state::<HostHandle>().try_get() {
                host.shutdown().await;
            }
            // Linux (the AppImage): the restart starts the new image with a plain spawn, which would hand it the old
            // image's mount keep-alive descriptor and keep the old image mounted until the new app quits.
            #[cfg(target_os = "linux")]
            {
                let changed = vw_platform::stop_descriptor_inheritance();
                tracing::info!(
                    changed,
                    "update: inherited descriptors closed for the restart"
                );
            }
            app.restart()
        })
    }
}

/// Test builds: use the actual ready-notification hook, including its native click callback.
#[cfg(feature = "e2e-script")]
pub(crate) fn test_notice(app: &AppHandle) {
    AppHooks { app: app.clone() }.notify(UpdateNotice::Ready {
        version: "0.1.6".to_owned(),
    });
}

/// The release manifest format: what `make-latest-json` writes must parse with the updater plugin's own
/// `RemoteRelease` and resolve every shipped target, so a release can never publish a manifest the app cannot read.
#[cfg(test)]
mod manifest_format {
    use tauri_plugin_updater::RemoteRelease;

    #[test]
    fn the_selected_entry_preserves_present_unreadable_minimums() {
        let url = tauri::Url::parse("https://example.invalid/chosen").unwrap();
        for field in [
            vw_host::update_os::MINIMUM_SYSTEM_VERSION,
            vw_host::update_os::MINIMUM_GLIBC,
        ] {
            for minimum in [serde_json::json!(7), serde_json::json!(null)] {
                let raw = serde_json::json!({"platforms": {
                    "other": {"url": "https://example.invalid/other", field: "14.0"},
                    "chosen": {"url": url.as_str(), "signature": "sig", field: minimum},
                }});
                assert_eq!(
                    super::entry_minimum(&raw, &url, "sig", "chosen", None, field),
                    Ok(Some(&minimum))
                );
            }
            let raw = serde_json::json!({"platforms": {
                "chosen": {"url": url.as_str(), "signature": "sig"},
                "other": {"url": "https://example.invalid/other", field: 7},
            }});
            assert_eq!(
                super::entry_minimum(&raw, &url, "sig", "chosen", None, field),
                Ok(None)
            );
        }
    }

    #[test]
    fn the_release_manifest_parses_with_the_plugin() {
        let base = make_latest_json::release_base("1.2.3");
        let entries: Vec<(String, String, String)> = make_latest_json::PLATFORMS
            .iter()
            .map(|(key, _)| {
                (
                    (*key).to_owned(),
                    format!("{base}asset-{key}"),
                    format!("sig-{key}"),
                )
            })
            .collect();
        let borrowed: Vec<(&str, &str, &str)> = entries
            .iter()
            .map(|(k, u, s)| (k.as_str(), u.as_str(), s.as_str()))
            .collect();
        let minimums = make_latest_json::Minimums {
            macos: Some("11.0"),
            windows: Some("10.0.17763"),
            linux_glibc: Some("2.39"),
        };
        let text = make_latest_json::render(
            "1.2.3",
            "Notes.",
            "2026-10-12T09:00:00Z",
            &borrowed,
            &minimums,
        );
        let release: RemoteRelease = serde_json::from_str(&text).unwrap();
        assert_eq!(release.version.to_string(), "1.2.3");
        assert_eq!(release.notes.as_deref(), Some("Notes."));
        assert_eq!(release.pub_date.unwrap().unix_timestamp(), 1_791_795_600);
        // The plugin looks up `{os}-{arch}-{installer}`, then `{os}-{arch}`: the plain keys are what it finds.
        for (key, url, signature) in &entries {
            assert_eq!(release.download_url(key).unwrap().as_str(), url);
            assert_eq!(release.signature(key).unwrap(), signature);
        }
        // Each entry's minimum reaches the app's system check under the field that system reads (unknown fields to
        // the plugin itself, so older apps read the same manifest): macOS and Windows a system version, Linux glibc.
        let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
        let url = |key: &str| tauri::Url::parse(&format!("{base}asset-{key}")).unwrap();
        let (system, glibc) = (
            vw_host::update_os::MINIMUM_SYSTEM_VERSION,
            vw_host::update_os::MINIMUM_GLIBC,
        );
        let found = |key: &str, field: &str| {
            super::entry_minimum(&raw, &url(key), &format!("sig-{key}"), key, None, field).unwrap()
        };
        let text = |key: &str, field: &str| found(key, field).and_then(serde_json::Value::as_str);
        assert_eq!(text("darwin-aarch64", system), Some("11.0"));
        assert_eq!(text("windows-x86_64", system), Some("10.0.17763"));
        assert_eq!(text("linux-x86_64", glibc), Some("2.39"));
        assert_eq!(found("linux-x86_64", system), None);
        assert_eq!(found("darwin-aarch64", glibc), None);
        assert!(
            super::entry_minimum(
                &serde_json::json!({}),
                &url("darwin-aarch64"),
                "sig-darwin-aarch64",
                "darwin-aarch64",
                None,
                system,
            )
            .is_err()
        );
        // This computer reads the field of its own system, with its own version.
        let (os, field, current) = super::this_system();
        if cfg!(target_os = "linux") {
            assert_eq!((os, field), ("Linux", glibc));
            assert!(current.is_some(), "the glibc version is read");
        } else if cfg!(target_os = "windows") {
            assert_eq!((os, field), ("Windows", system));
            assert!(current.is_some_and(|v| v.starts_with("10.0.")));
        } else if cfg!(target_os = "macos") {
            assert_eq!((os, field), ("macOS", system));
            assert!(current.is_some());
        }
        // A development build's stand-in version replaces the system version on macOS and Windows only; Linux
        // keeps reading its glibc.
        let (os, field, stand_in) = super::this_system_with(Some("13.6.1".to_owned()));
        if cfg!(target_os = "linux") {
            assert_eq!((os, field), ("Linux", glibc));
            assert_ne!(stand_in.as_deref(), Some("13.6.1"));
        } else if cfg!(any(target_os = "macos", target_os = "windows")) {
            assert_eq!(field, system);
            assert_eq!(stand_in.as_deref(), Some("13.6.1"));
        }
        // The running build's own target is one of them (x86_64 Windows/Linux, Apple-silicon macOS).
        if let Some(target) = tauri_plugin_updater::target() {
            let shipped = make_latest_json::PLATFORMS
                .iter()
                .any(|(key, _)| *key == target);
            let expected = cfg!(any(
                all(target_os = "windows", target_arch = "x86_64"),
                all(target_os = "linux", target_arch = "x86_64"),
                all(target_os = "macos", target_arch = "aarch64")
            ));
            assert_eq!(shipped, expected, "target {target}");
        }
    }
}
