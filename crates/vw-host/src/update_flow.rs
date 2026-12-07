//! The update flow: notify, download, then ask. One [`UpdateManager`] owns the state machine, the
//! downloaded package on disk and the user's consent; the network side and the OS are behind the traits of
//! [`crate::update_view`], so everything here runs without Tauri and is tested against a scripted backend.
//!
//! State machine:
//! `idle -> checking -> available -> downloading -> ready -> installing -> restarting`, plus `failed`.
//! Link-only installs stop at `available`. A verified package on disk starts the flow at `ready`. An offer for a
//! newer system than this computer has stops at `osTooOld` (`checking -> osTooOld`): nothing is downloaded from
//! there, and the next check starts over.
//!
//! **Consent is a security property and is enforced here, not in the UI.** [`UpdateManager::install`] installs
//! only when a consent for exactly the current `ready` version is recorded; [`UpdateManager::consent`] records it
//! for the main window (the click) or the Debug API (its request: it acts as the user). A consent is
//! single use, bound to one version, and dies with any state change. There is no other path to the backend's `install`.
//!
//! Invariants:
//! - `ready` is reached only after our own signature check of the package ([`crate::update_verify`]); the package
//!   is verified again when it is read back for the install.
//! - The app never installs or restarts without that consent.
//! - App update operations are exclusive: a second action while one runs gets [`UpdateError::Busy`].
//! - State locks are never held across an await.
//!
//! The consent and install half is in [`crate::update_consent`] (same type, a second `impl`).
//!
//! **Companion check.** The app can attach one more check ([`UpdateManager::set_companion_check`]: the
//! signed supported-Vibe manifest on the same channel). It runs inside [`UpdateManager::check`], concurrently with
//! the app's own check. Checks remain exclusive with each other, while app update actions can proceed
//! after the app's own check finishes.
//!
//! Depends on: tokio (`watch`), [`crate::settings`],
//! [`crate::updates`] (status file), [`crate::update_store`], [`crate::update_view`], [`crate::update_verify`].
//! Called by: `app` (`updater.rs`, `commands.rs`), the private tests.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vw_platform::sync::LockRecover;

use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::settings::HostSettings;
use crate::update_store::{Pending, UpdateStore};
pub use crate::update_view::{
    BoxFuture, InstallMode, MacosLocationFacts, OFFICIAL_RELEASE_TAGS, Offer, Phase, Progress,
    Stage, UpdateBackend, UpdateHooks, UpdateNotice, UpdateRequester, UpdateView, release_page_for,
};
use crate::updates::UpdateStatus;

/// Why an action was refused or failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    /// Another update step is running.
    #[error("an update step is already running")]
    Busy,
    /// The action does not fit the current state (nothing to download / install).
    #[error("there is no update waiting for that")]
    WrongState,
    /// Installing needs the user's agreement first; none is recorded.
    #[error("installing needs your agreement first")]
    ConsentRequired,
    /// Vibe Work does not update this copy itself (.deb, .rpm, a plain binary): the user installs the new version
    /// from the release page (our packages come from the release page, not from a package repository).
    #[error(
        "Vibe Work does not update this copy itself: download the new version from the release page"
    )]
    LinkOnly,
    /// macOS runs this copy from a temporary read-only location.
    #[error(
        "This copy is running from a temporary read-only location. Move Vibe Work into Applications, then open it from there to update."
    )]
    MacosTranslocated,
    /// macOS runs this copy from a read-only disk or volume (for example, a mounted disk image).
    #[error(
        "This copy is in a read-only location and cannot be replaced here. Move Vibe Work into Applications or another writable folder, then open it from there to update."
    )]
    MacosReadOnly,
    /// A step failed; the text says why in plain words.
    #[error("{0}")]
    Failed(String),
}

pub(crate) fn macos_blocked_error(mode: InstallMode) -> Option<UpdateError> {
    match mode {
        InstallMode::MacosTranslocated => Some(UpdateError::MacosTranslocated),
        InstallMode::MacosReadOnly => Some(UpdateError::MacosReadOnly),
        InstallMode::InApp | InstallMode::LinkOnly => None,
    }
}

/// What the manager needs to know about this build and installation.
#[derive(Debug, Clone)]
pub struct UpdateConfig {
    /// The running version.
    pub current: String,
    /// The channel's `pubkey` (base64 minisign public key, as in the Tauri config).
    pub pubkey: String,
    /// Whether this copy can update here, uses the release page, or must first be moved on macOS.
    pub mode: InstallMode,
    /// The app's data folder (`updates/`, `updates.json`, `settings.json` live here).
    pub data_dir: PathBuf,
}

/// A recorded agreement to install one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Consent {
    pub(crate) version: String,
}

pub(crate) struct State {
    pub(crate) phase: Phase,
    pub(crate) offer: Option<Offer>,
    pub(crate) pending: Option<Pending>,
    pub(crate) consent: Option<Consent>,
    pub(crate) busy: bool,
    pub(crate) auto_download: bool,
    pub(crate) last_checked: Option<u64>,
    pub(crate) status: UpdateStatus,
}

/// A check that runs together with every app update check; its result is its own business.
pub type CompanionCheck = Arc<dyn Fn() -> BoxFuture<()> + Send + Sync>;

/// How often the first automatic check asks whether the route is verified yet.
pub const ROUTE_POLL: Duration = Duration::from_secs(30);
/// How long the first automatic check waits for the route before it runs anyway.
pub const ROUTE_WAIT_LIMIT: Duration = Duration::from_secs(10 * 60);

/// Says whether the network route the update checks need is verified. The automatic check only waits on it;
/// every check still asks the route itself, so this never lets a check past the route's own gate.
pub type RouteGate = Arc<dyn Fn() -> bool + Send + Sync>;

pub(crate) struct Inner {
    pub(crate) cfg: UpdateConfig,
    pub(crate) companion: Mutex<Option<CompanionCheck>>,
    route_gate: Mutex<Option<RouteGate>>,
    check_in_flight: tokio::sync::Mutex<()>,
    pub(crate) backend: Arc<dyn UpdateBackend>,
    pub(crate) hooks: Arc<dyn UpdateHooks>,
    pub(crate) store: UpdateStore,
    pub(crate) state: Mutex<State>,
    pub(crate) tx: watch::Sender<UpdateView>,
}

/// The update flow of one running app. Cheap to clone.
#[derive(Clone)]
pub struct UpdateManager(pub(crate) Arc<Inner>);

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn is_newer(candidate: &str, current: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(current),
    ) {
        (Ok(a), Ok(b)) => a > b,
        _ => false,
    }
}

impl UpdateManager {
    /// Creates the manager. A verified package left on disk by an earlier run starts the flow at `ready`.
    #[must_use]
    pub fn new(
        cfg: UpdateConfig,
        backend: Arc<dyn UpdateBackend>,
        hooks: Arc<dyn UpdateHooks>,
    ) -> Self {
        let store = UpdateStore::new(&cfg.data_dir);
        let settings = HostSettings::load(&cfg.data_dir.join("settings.json"));
        let mut status = std::fs::read(cfg.data_dir.join("updates.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<UpdateStatus>(&bytes).ok())
            .unwrap_or_else(|| UpdateStatus::new(&cfg.current));
        status.current.clone_from(&cfg.current);
        // A translocated copy still shows an already verified package, with the move instruction.
        // Package-manager installs never resume a package.
        let pending = if cfg.mode == InstallMode::LinkOnly {
            None
        } else {
            store.load(&cfg.pubkey, &cfg.current)
        };
        let (phase, offer) = match &pending {
            Some(p) => (
                Phase::Ready {
                    version: p.version.clone(),
                    notes: p.notes.clone(),
                },
                Some(Offer {
                    version: p.version.clone(),
                    notes: p.notes.clone(),
                    signature: p.signature.clone(),
                    os_too_old: None,
                }),
            ),
            None => (Phase::Idle, None),
        };
        let state = State {
            phase,
            offer,
            pending,
            consent: None,
            busy: false,
            auto_download: settings.auto_download(),
            last_checked: None,
            status,
        };
        let view = Self::view_of(&cfg, &state);
        Self(Arc::new(Inner {
            cfg,
            companion: Mutex::new(None),
            route_gate: Mutex::new(None),
            check_in_flight: tokio::sync::Mutex::new(()),
            backend,
            hooks,
            store,
            state: Mutex::new(state),
            tx: watch::channel(view).0,
        }))
    }

    fn view_of(cfg: &UpdateConfig, state: &State) -> UpdateView {
        UpdateView {
            current: cfg.current.clone(),
            mode: cfg.mode,
            auto_download: state.auto_download,
            release_page: state
                .offer
                .as_ref()
                .and_then(|o| release_page_for(&o.version)),
            last_checked: state.last_checked,
            phase: state.phase.clone(),
        }
    }

    /// Runs `f` on the state under the lock and publishes the resulting view if it changed.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut state = self.0.state.lock_or_recover();
        let result = f(&mut state);
        let view = Self::view_of(&self.0.cfg, &state);
        drop(state);
        self.0.tx.send_if_modified(|current| {
            if *current == view {
                false
            } else {
                *current = view;
                true
            }
        });
        result
    }

    /// The current view.
    #[must_use]
    pub fn view(&self) -> UpdateView {
        self.0.tx.borrow().clone()
    }

    /// A receiver that wakes on every view change (the first value is the current one).
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<UpdateView> {
        self.0.tx.subscribe()
    }

    /// Attaches the check that runs together with every [`UpdateManager::check`] (the supported-Vibe
    /// manifest). Replaces an earlier one.
    pub fn set_companion_check(&self, check: CompanionCheck) {
        *self.0.companion.lock_or_recover() = Some(check);
    }

    /// Attaches the route gate [`UpdateManager::spawn_check`] waits on before its first check.
    pub fn set_route_gate(&self, gate: RouteGate) {
        *self.0.route_gate.lock_or_recover() = Some(gate);
    }

    /// Checks after `delay`, then every 24 hours while the application keeps running.
    ///
    /// With a route gate attached ([`UpdateManager::set_route_gate`]) the first check waits until the gate says
    /// the route is verified: it asks every [`ROUTE_POLL`], for at most [`ROUTE_WAIT_LIMIT`] (once per launch; the
    /// daily checks do not wait). When the limit passes the first check runs anyway, so it meets the route's own gate
    /// and records its answer like before.
    pub fn spawn_check(&self, runtime: &Handle, delay: Duration) {
        let this = self.clone();
        runtime.spawn(async move {
            tokio::time::sleep(delay).await;
            this.wait_for_route().await;
            loop {
                if let Err(error) = this.check().await {
                    tracing::info!(%error, "update check not run");
                }
                tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
            }
        });
    }

    async fn wait_for_route(&self) {
        let Some(gate) = self.0.route_gate.lock_or_recover().clone() else {
            return;
        };
        let mut waited = Duration::ZERO;
        while !gate() && waited < ROUTE_WAIT_LIMIT {
            tracing::info!("update check: waiting for the network route");
            tokio::time::sleep(ROUTE_POLL).await;
            waited += ROUTE_POLL;
        }
    }

    pub(crate) fn acquire(&self) -> Result<(), UpdateError> {
        self.with(|s| {
            if s.busy {
                Err(UpdateError::Busy)
            } else {
                s.busy = true;
                Ok(())
            }
        })
    }

    pub(crate) fn release(&self) {
        self.with(|s| s.busy = false);
    }

    pub(crate) fn save_status(&self, outcome: &str, version: Option<&str>, error: Option<&str>) {
        let status = self.with(|s| {
            s.status.checked_at = now();
            outcome.clone_into(&mut s.status.outcome);
            s.status.version = version.map(str::to_owned);
            s.status.error = error.map(str::to_owned);
            s.status.clone()
        });
        if let Err(error) = status.save(&self.0.cfg.data_dir.join("updates.json")) {
            tracing::warn!(%error, "updates.json not written");
        }
    }

    /// Sends the OS notification once per kind and version (remembered in `updates.json`).
    pub(crate) fn notify_once(&self, notice: UpdateNotice) {
        let (first, status) = self.with(|s| {
            let (slot, version) = match &notice {
                UpdateNotice::Available { version, .. }
                | UpdateNotice::MoveToApplications { version }
                | UpdateNotice::ReadOnlyLocation { version } => {
                    (&mut s.status.notified_available, version)
                }
                UpdateNotice::Ready { version } => (&mut s.status.notified_ready, version),
            };
            if slot.as_deref() == Some(version.as_str()) {
                (false, s.status.clone())
            } else {
                *slot = Some(version.clone());
                (true, s.status.clone())
            }
        });
        if first {
            let _ = status.save(&self.0.cfg.data_dir.join("updates.json"));
            self.0.hooks.notify(notice);
        }
    }

    /// Asks the server for a newer version and acts on the answer: link-only stops at `available`; in-app
    /// downloads at once when "download automatically" is on, otherwise waits at `available`. Returns when
    /// the companion check and any automatic download have finished.
    ///
    /// # Errors
    /// [`UpdateError::Busy`] when another check or app update step is running. A failed check is not an error:
    /// it becomes the `failed` phase.
    pub async fn check(&self) -> Result<(), UpdateError> {
        let _check = self
            .0
            .check_in_flight
            .try_lock()
            .map_err(|_| UpdateError::Busy)?;
        self.acquire()?;
        let companion = self.0.companion.lock_or_recover().clone();
        let also = async move {
            if let Some(check) = companion {
                check().await;
            }
        };
        tokio::join!(self.check_inner(), also);
        Ok(())
    }

    async fn check_inner(&self) {
        let kept_ready = self.with(|s| {
            let ready = matches!(s.phase, Phase::Ready { .. });
            if !ready {
                s.phase = Phase::Checking;
            }
            ready
        });
        let answer = self.0.backend.check().await;
        let stamp = now();
        self.with(|s| s.last_checked = Some(stamp));
        let available = match answer {
            Err(error) => {
                tracing::info!(%error, "update check failed");
                // A failed announcement check leaves the verified package on disk available.
                if !kept_ready {
                    self.fail(Stage::Check, error, None);
                }
                None
            }
            Ok(None) => {
                self.0.store.clear();
                self.with(|s| {
                    s.phase = Phase::Idle;
                    s.offer = None;
                    s.pending = None;
                    s.consent = None;
                });
                self.save_status("upToDate", None, None);
                None
            }
            Ok(Some(offer)) => self.apply_offer(offer).await,
        };
        // Finish the app check before the companion comes back. An offer with a Download
        // button must become visible in the same state change that allows the download.
        self.with(|s| {
            s.busy = false;
            if let Some(offer) = available {
                Self::show_available(s, offer);
            }
        });
    }

    pub(crate) fn fail(&self, stage: Stage, error: String, version: Option<String>) {
        self.save_status("failed", version.as_deref(), Some(&error));
        self.with(|s| {
            s.consent = None;
            s.phase = Phase::Failed {
                stage,
                error,
                version,
            };
        });
    }

    /// Returns an offer to publish when the check releases the app update flag.
    async fn apply_offer(&self, offer: Offer) -> Option<Offer> {
        if !is_newer(&offer.version, &self.0.cfg.current) {
            let error = format!(
                "the update server offered version {}, which is not newer than {}; ignored",
                offer.version, self.0.cfg.current
            );
            self.fail(Stage::Check, error, Some(offer.version));
            return None;
        }
        if let Some(need) = offer.os_too_old.clone() {
            // Before anything is downloaded: a package this system cannot open is never fetched (no notification;
            // the notice says why).
            tracing::info!(version = %offer.version, os = %need.os, minimum = %need.minimum, current = %need.current,
                "update: this system is older than the new version needs; not downloaded");
            self.0.store.clear();
            self.with(|s| {
                s.pending = None;
                s.consent = None;
                s.offer = Some(offer.clone());
                s.phase = Phase::OsTooOld {
                    version: offer.version.clone(),
                    os: need.os,
                    minimum: need.minimum,
                    current: need.current,
                };
            });
            self.save_status("osTooOld", Some(&offer.version), None);
            return None;
        }
        let same_as_pending = self.with(|s| {
            s.pending
                .as_ref()
                .is_some_and(|p| p.version == offer.version && p.signature == offer.signature)
        });
        if same_as_pending {
            // The verified package on disk is this announcement: keep it (and re-bind the offer's details).
            let version = offer.version.clone();
            self.with(|s| {
                s.offer = Some(offer.clone());
                s.consent = None;
                s.phase = Phase::Ready {
                    version: offer.version.clone(),
                    notes: offer.notes.clone(),
                };
            });
            self.save_status("ready", Some(&version), None);
            return None;
        }
        // A different (newer) announcement makes any stored package stale.
        self.0.store.clear();
        let mode = self.0.cfg.mode;
        let downloading = self.with(|s| {
            let downloading = s.auto_download && mode == InstallMode::InApp;
            if downloading {
                Self::show_available(s, offer.clone());
            }
            downloading
        });
        self.save_status("available", Some(&offer.version), None);
        let notice = match mode {
            InstallMode::MacosTranslocated => UpdateNotice::MoveToApplications {
                version: offer.version.clone(),
            },
            InstallMode::MacosReadOnly => UpdateNotice::ReadOnlyLocation {
                version: offer.version.clone(),
            },
            InstallMode::InApp | InstallMode::LinkOnly => UpdateNotice::Available {
                version: offer.version.clone(),
                downloading,
                link_only: mode == InstallMode::LinkOnly,
            },
        };
        self.notify_once(notice);
        if downloading {
            self.download_inner(offer).await;
            None
        } else {
            Some(offer)
        }
    }

    fn show_available(s: &mut State, offer: Offer) {
        s.pending = None;
        s.consent = None;
        s.phase = Phase::Available {
            version: offer.version.clone(),
            notes: offer.notes.clone(),
        };
        s.offer = Some(offer);
    }

    /// Sets "Download updates automatically" and saves it in `settings.json`.
    ///
    /// # Errors
    /// The I/O error text when the file cannot be written (the setting then stays as it was).
    pub fn set_auto_download(&self, on: bool) -> Result<(), UpdateError> {
        let path = self.0.cfg.data_dir.join("settings.json");
        let mut settings = HostSettings::load(&path);
        settings.auto_download = Some(on);
        settings
            .save(&path)
            .map_err(|e| UpdateError::Failed(format!("cannot save the setting: {e}")))?;
        self.with(|s| s.auto_download = on);
        Ok(())
    }
}
