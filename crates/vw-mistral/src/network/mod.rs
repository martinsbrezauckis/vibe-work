//! The proxy and certificate settings every HTTPS client of the core uses: the six values Vibe knows (`HTTP_PROXY`,
//! `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, `SSL_CERT_DIR`; Vibe's `/proxy-setup`, protocol
//! `config/proxy/read|write`).
//!
//! Vibe's model traffic does not leave through Vibe: its provider address is the local model proxy
//! (vw-keyproxy), which forwards to Mistral with this crate's client. So a proxy saved for Vibe alone would
//! not move one model request. When the user saves in Settings, the core writes the values to Vibe (its `.env`, for
//! Vibe's own traffic) **and to a file of its own** in the app's data folder ([`settings_file`]), and reads only that
//! file at its start.
//!
//! **Trust boundary:** core clients never take routing or CA authority from Vibe's `.env`. The key service reads it
//! only to migrate and forward Vibe's own traffic. The agent can write that file, and the core's clients carry
//! the real Mistral key (the model proxy adds it), so a proxy and certificate authority planted there would let
//! an agent read the key at the next launch. Vibe holds only the placeholder key, so its own use of the `.env` is
//! harmless. The app-data file is agent-writable too: custom values are authenticated with a random key in the
//! Mistral key's vault, rotated on every persisted Save after native confirmation. Saved CA bytes are authenticated
//! snapshots fixed before confirmation; replacing the protected key also revokes all older authenticated records.
//!
//! Rules, copied from Vibe (`vibe/utils/http.py`, `vibe/core/config/vibe_schema.py`) so both sides agree:
//! - A value in the process environment (either case) wins over the same key in the file; the file fills the gaps.
//! - The proxy for a request is picked by its scheme (`HTTP_PROXY` for http, `HTTPS_PROXY` for https), then
//!   `ALL_PROXY`; with none of them set the request goes direct (here: with the system's own proxy settings, as
//!   before this module existed).
//! - A certificate file or folder is added to the trusted certificates; it never replaces them.
//!
//! Depends on: reqwest, `serde_json`, tracing, std. Called by: `client` (every client it builds), vw-core-api
//! (`network`: read, test, save), the app (`startup`: loads the saved settings before the first client exists), vw-gate
//! (`confirm_text`: masking).
//! Invariants:
//! - Settings are applied at launch and after a confirmed Save. The key service rebuilds its clients, and
//!   retained app request clients check the current route before opening a new socket.
//! - An invalid selected manual proxy refuses that request type before a direct socket opens.
//!   Unreadable certificate values are logged without their content and skipped.
//! - Nothing here logs a proxy address unmasked.

#[cfg(feature = "proxy-transports")]
mod guard;
#[cfg(feature = "proxy-transports")]
pub use guard::{guard_current, guard_settings};

mod check;
mod prepare;
mod probe;
mod record;
mod route;
pub use route::ProxyRoute;
mod system;

pub use system::{
    SystemProxy, SystemProxyLease, clear_system_proxy_if, set_system_proxy, system_proxy_settings,
    update_route_ready,
};

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

pub use check::{
    CertCheck, LOOPBACK, MAX_CERT_BYTES, MAX_VALUE_LEN, check_certificate_dir,
    check_certificate_file, check_no_proxy, check_path_text, check_proxy_url, form_proxy_url,
    has_sign_in, mask_proxy_url, scrub, with_loopback, without_loopback,
};
pub use prepare::{PreparedSettings, prepare_settings};
pub use probe::{
    Probe, ProbeKind, classify_guarded_probe, classify_request_error, probe, proxy_dial_failed,
};
pub use record::{LoadedSettings, NetworkMacKey, read_settings, seal_settings};

/// Vibe's six keys, in the order its `/proxy-setup` lists them.
pub const KEYS: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// The core's settings file is read up to this many bytes (a larger file is not a settings file).
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// A certificate folder is read up to this many files.
const MAX_DIR_FILES: usize = 1000;

/// One set of proxy and certificate values. Empty means "not set".
#[derive(Clone, Default, PartialEq, Eq)]
pub struct NetworkSettings {
    /// Per-proxy TLS roots recovered from its vault item, never from a mutable Vibe certificate path.
    pub proxy_certificates: std::collections::BTreeMap<String, Vec<Vec<u8>>>,
    /// Opaque vault item ids for proxy sign-ins. The MAC covers these along with the public endpoints.
    pub proxy_credentials: std::collections::BTreeMap<String, String>,
    /// `HTTP_PROXY`: the proxy for http requests.
    pub http_proxy: Option<String>,
    /// `HTTPS_PROXY`: the proxy for https requests.
    pub https_proxy: Option<String>,
    /// `ALL_PROXY`: the proxy for any request the two above do not cover.
    pub all_proxy: Option<String>,
    /// `NO_PROXY`: comma-separated hosts, domains, addresses and ranges that bypass the proxy.
    pub no_proxy: Option<String>,
    /// `SSL_CERT_FILE`: a PEM file of extra trusted certificates.
    pub ssl_cert_file: Option<PathBuf>,
    /// `SSL_CERT_DIR`: a folder of extra trusted certificates.
    pub ssl_cert_dir: Option<PathBuf>,
    // The app-only choice is authenticated in its own record, never taken from an environment or Vibe file.
    proxy_disabled: bool,
    // Only verified records supply these snapshots; launch never rereads saved CA paths.
    file_certificates: Option<Vec<u8>>,
    dir_certificates: Option<Vec<Vec<u8>>>,
    /// Runtime-only barrier after a saved record fails authentication. Never persisted.
    key_traffic_blocked: bool,
}

impl fmt::Debug for NetworkSettings {
    /// The addresses with their sign-in hidden: a `Debug` of the settings is safe to log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let masked = |value: &Option<String>| value.as_deref().map(mask_proxy_url);
        f.debug_struct("NetworkSettings")
            .field("http_proxy", &masked(&self.http_proxy))
            .field("https_proxy", &masked(&self.https_proxy))
            .field("all_proxy", &masked(&self.all_proxy))
            .field("no_proxy", &self.no_proxy)
            .field("proxy_enabled", &self.proxy_enabled())
            .field("ssl_cert_file", &self.ssl_cert_file)
            .field("ssl_cert_dir", &self.ssl_cert_dir)
            .finish_non_exhaustive()
    }
}

/// Which requests a proxy address serves.
#[derive(Clone, Copy)]
enum Covers {
    Http,
    Https,
    All,
}

impl Covers {
    fn proxy(self, address: &str) -> reqwest::Result<reqwest::Proxy> {
        match self {
            Self::Http => reqwest::Proxy::http(address),
            Self::Https => reqwest::Proxy::https(address),
            Self::All => reqwest::Proxy::all(address),
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

impl NetworkSettings {
    /// The settings `lookup` answers for each of [`KEYS`]. A key it does not know, or knows as empty, is unset.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            http_proxy: non_empty(lookup("HTTP_PROXY")),
            https_proxy: non_empty(lookup("HTTPS_PROXY")),
            all_proxy: non_empty(lookup("ALL_PROXY")),
            no_proxy: non_empty(lookup("NO_PROXY")),
            ssl_cert_file: non_empty(lookup("SSL_CERT_FILE")).map(PathBuf::from),
            ssl_cert_dir: non_empty(lookup("SSL_CERT_DIR")).map(PathBuf::from),
            ..Self::default()
        }
    }

    /// The values as JSON. Custom values require [`seal_settings`] before persistence; this text alone is untrusted.
    #[must_use]
    pub fn to_file_text(&self) -> String {
        let values: serde_json::Map<String, serde_json::Value> = KEYS
            .iter()
            .filter_map(|key| self.get(key).map(|value| ((*key).to_owned(), value.into())))
            .collect();
        serde_json::to_string_pretty(&values).unwrap_or_else(|_| "{}".to_owned())
    }

    /// The no-proxy list Vibe's child process should get from the app instead of the one in its `.env`, when the app
    /// itself runs with a proxy in its environment: Vibe lets a non-empty `NO_PROXY` of its process environment win
    /// over its `.env`, so the list saved in Settings (in `self`, the effective settings) must travel in the
    /// environment too. `None` when the environment has no proxy or no list is saved.
    #[must_use]
    pub fn child_no_proxy(&self, environment: &Self) -> Option<String> {
        environment
            .has_proxy()
            .then(|| self.no_proxy.clone())
            .flatten()
    }

    /// The settings this process's environment defines. For the proxy keys the lower-case spelling wins over the
    /// upper-case one, as in Python's `getproxies`, which Vibe uses.
    #[must_use]
    pub fn from_environment() -> Self {
        Self::from_lookup(|key| {
            let get = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
            match key {
                "SSL_CERT_FILE" | "SSL_CERT_DIR" => get(key),
                _ => get(&key.to_ascii_lowercase()).or_else(|| get(key)),
            }
        })
    }

    /// What applies when the file holds `saved` and the process environment holds `environment`: per key, the
    /// environment first.
    #[must_use]
    pub fn effective(saved: &Self, environment: &Self) -> Self {
        Self {
            proxy_certificates: environment
                .proxy_certificates
                .iter()
                .chain(
                    saved
                        .proxy_certificates
                        .iter()
                        .filter(|(key, _)| environment.get(key).is_none()),
                )
                .map(|(key, roots)| (key.clone(), roots.clone()))
                .collect(),
            proxy_credentials: environment
                .proxy_credentials
                .iter()
                .chain(
                    saved
                        .proxy_credentials
                        .iter()
                        .filter(|(key, _)| environment.get(key).is_none()),
                )
                .map(|(key, id)| (key.clone(), id.clone()))
                .collect(),
            http_proxy: environment
                .http_proxy
                .clone()
                .or_else(|| saved.http_proxy.clone()),
            https_proxy: environment
                .https_proxy
                .clone()
                .or_else(|| saved.https_proxy.clone()),
            all_proxy: environment
                .all_proxy
                .clone()
                .or_else(|| saved.all_proxy.clone()),
            no_proxy: environment
                .no_proxy
                .clone()
                .or_else(|| saved.no_proxy.clone()),
            ssl_cert_file: environment
                .ssl_cert_file
                .clone()
                .or_else(|| saved.ssl_cert_file.clone()),
            ssl_cert_dir: environment
                .ssl_cert_dir
                .clone()
                .or_else(|| saved.ssl_cert_dir.clone()),
            file_certificates: environment
                .ssl_cert_file
                .is_none()
                .then(|| saved.file_certificates.clone())
                .flatten(),
            dir_certificates: environment
                .ssl_cert_dir
                .is_none()
                .then(|| saved.dir_certificates.clone())
                .flatten(),
            proxy_disabled: saved.proxy_route(Some(environment)) == ProxyRoute::Direct,
            key_traffic_blocked: saved.key_traffic_blocked || environment.key_traffic_blocked,
        }
    }

    /// The value of one of [`KEYS`] as text (`None` when unset).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        match key {
            "HTTP_PROXY" => self.http_proxy.clone(),
            "HTTPS_PROXY" => self.https_proxy.clone(),
            "ALL_PROXY" => self.all_proxy.clone(),
            "NO_PROXY" => self.no_proxy.clone(),
            "SSL_CERT_FILE" => self
                .ssl_cert_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            "SSL_CERT_DIR" => self
                .ssl_cert_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            _ => None,
        }
    }

    /// True when no key is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.proxy_enabled() && KEYS.iter().all(|key| self.get(key).is_none())
    }

    /// Whether this record uses proxies. The default and legacy records use the proxy.
    #[must_use]
    pub fn proxy_enabled(&self) -> bool {
        self.proxy_route(None) != ProxyRoute::Direct
    }

    /// Set the app-owned mode without changing the saved proxy addresses or exceptions.
    #[must_use]
    pub fn with_proxy_enabled(mut self, enabled: bool) -> Self {
        self.proxy_disabled = !enabled;
        self
    }

    /// True when at least one proxy address is set.
    #[must_use]
    pub fn has_proxy(&self) -> bool {
        self.http_proxy.is_some() || self.https_proxy.is_some() || self.all_proxy.is_some()
    }

    /// True when proxy routing or extra trust anchors require authenticated Save provenance.
    #[must_use]
    pub fn has_custom(&self) -> bool {
        self.proxy_disabled
            || self.has_proxy()
            || self.no_proxy.is_some()
            || self.ssl_cert_file.is_some()
            || self.ssl_cert_dir.is_some()
    }

    /// The same settings with a different value for one key (`None` clears it).
    #[must_use]
    pub fn with(mut self, key: &str, value: Option<String>) -> Self {
        let value = non_empty(value);
        if self.get(key) == value {
            return self;
        }
        self.proxy_credentials.remove(key);
        self.proxy_certificates.remove(key);
        match key {
            "HTTP_PROXY" => self.http_proxy = value,
            "HTTPS_PROXY" => self.https_proxy = value,
            "ALL_PROXY" => self.all_proxy = value,
            "NO_PROXY" => self.no_proxy = value,
            "SSL_CERT_FILE" => {
                self.ssl_cert_file = value.map(PathBuf::from);
                self.file_certificates = None;
            }
            "SSL_CERT_DIR" => {
                self.ssl_cert_dir = value.map(PathBuf::from);
                self.dir_certificates = None;
            }
            _ => {}
        }
        self
    }

    /// `builder` with these settings: the proxies (each with the no-proxy list and the addresses of this computer
    /// on it) and the extra trusted certificates. On Windows/macOS, the app-owned native relay fills
    /// unconfigured request types when installed by the key service. Linux keeps reqwest's proxy handling.
    pub fn apply(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        system::apply(self, builder)
    }

    /// Stop every new connector socket built from this snapshot after a saved record was rejected.
    /// The key service rebuilds clients from a fresh snapshot after an authenticated restart or unlock.
    #[must_use]
    pub fn block_key_traffic(mut self) -> Self {
        self.key_traffic_blocked = true;
        self
    }

    /// The update client's route stays authorized for every new connection, including after a
    /// vault transition or relay shutdown while a check or package download is in progress.
    pub fn apply_update(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        self.apply_current_route(builder, true)
    }

    /// Apply a snapshot to an app-owned client that may still have clones in an ongoing operation.
    pub(crate) fn apply_current_route(
        &self,
        builder: reqwest::ClientBuilder,
        update: bool,
    ) -> reqwest::ClientBuilder {
        self.guard_current_route(self.apply(builder), update)
    }

    pub(crate) fn guard_current_route(
        &self,
        builder: reqwest::ClientBuilder,
        update: bool,
    ) -> reqwest::ClientBuilder {
        let route = self.clone();
        // A retained client must recheck the route even for a follow-up request. Idle HTTP/1
        // connections and an active HTTP/2 session could otherwise bypass the connector check.
        builder
            .pool_max_idle_per_host(0)
            .http1_only()
            .connector_layer(tower::filter::FilterLayer::new(move |request| {
                if *current() == route && (!update || system::update_route_ready()) {
                    Ok(request)
                } else {
                    Err(std::io::Error::other("the network route changed"))
                }
            }))
    }

    fn apply_values(&self, mut builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        if self.key_traffic_blocked {
            builder = builder.connector_layer(tower::filter::FilterLayer::new(|_| {
                Err(std::io::Error::other(
                    "saved Network settings were rejected",
                ))
            }));
        }
        if self.proxy_route(None) == ProxyRoute::Direct {
            return self.with_certificates(builder.no_proxy());
        }
        let invalid_http = self
            .http_proxy
            .as_deref()
            .is_some_and(|value| Covers::Http.proxy(value).is_err())
            || (self.http_proxy.is_none()
                && self
                    .all_proxy
                    .as_deref()
                    .is_some_and(|value| Covers::All.proxy(value).is_err()));
        let invalid_https = self
            .https_proxy
            .as_deref()
            .is_some_and(|value| Covers::Https.proxy(value).is_err())
            || (self.https_proxy.is_none()
                && self
                    .all_proxy
                    .as_deref()
                    .is_some_and(|value| Covers::All.proxy(value).is_err()));
        if self.has_proxy() {
            let bypass = reqwest::NoProxy::from_string(&with_loopback(
                self.no_proxy.as_deref().unwrap_or_default(),
            ));
            // The scheme-specific proxies come first, `ALL_PROXY` last: reqwest uses the first that matches.
            for (key, covers, address) in [
                ("HTTP_PROXY", Covers::Http, &self.http_proxy),
                ("HTTPS_PROXY", Covers::Https, &self.https_proxy),
                ("ALL_PROXY", Covers::All, &self.all_proxy),
            ] {
                let Some(address) = address else { continue };
                if let Ok(proxy) = covers.proxy(address) {
                    builder = builder.proxy(proxy.no_proxy(bypass.clone()));
                } else {
                    tracing::warn!(
                        key,
                        address = %mask_proxy_url(address),
                        "network settings: this proxy address is not usable"
                    );
                }
            }
        }
        if invalid_http || invalid_https {
            builder = builder.connector_layer(tower::filter::FilterLayer::new(move |request| {
                let shown = format!("{request:?}");
                let scheme = shown
                    .strip_prefix("Unnameable(")
                    .and_then(|text| text.strip_suffix(')'))
                    .and_then(|text| reqwest::Url::parse(text).ok())
                    .map(|url| url.scheme().to_owned());
                if matches!(scheme.as_deref(), Some("http") if invalid_http)
                    || matches!(scheme.as_deref(), Some("https") if invalid_https)
                    || scheme.is_none()
                {
                    Err(std::io::Error::other("manual proxy is not valid"))
                } else {
                    Ok(request)
                }
            }));
        }
        self.with_certificates(builder)
    }

    fn with_certificates(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        let certificates = self.certificates();
        if certificates.is_empty() {
            builder
        } else {
            builder.tls_certs_merge(certificates)
        }
    }

    /// Verified saved snapshots, or files for trusted environment values and key-free Test candidates.
    /// What cannot be read or parsed is logged and skipped.
    fn certificates(&self) -> Vec<reqwest::Certificate> {
        let mut found = Vec::new();
        if let Some(file) = &self.ssl_cert_file {
            let bytes = self
                .file_certificates
                .clone()
                .map_or_else(|| check::read_capped(file), Ok);
            match bytes.and_then(|bytes| check::parse_certificates(&bytes)) {
                Ok(certs) => found.extend(certs),
                Err(problem) => tracing::warn!(
                    file = %file.display(),
                    %problem,
                    "network settings: the certificate file is not used"
                ),
            }
        }
        if let Some(dir) = &self.ssl_cert_dir {
            match self
                .dir_certificates
                .clone()
                .map_or_else(|| certificate_files(dir), Ok)
            {
                Ok(files) => found.extend(
                    files
                        .iter()
                        .filter_map(|bytes| check::parse_certificates(bytes).ok())
                        .flatten(),
                ),
                Err(_) => {
                    tracing::warn!(dir = %dir.display(), "network settings: the certificate folder cannot be read");
                }
            }
        }
        found
    }
}

/// The certificates of the regular files in `dir` (a certificate folder holds PEM files, often under hash names);
/// a file that is no certificate file is skipped.
fn certificate_files(dir: &Path) -> Result<Vec<Vec<u8>>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|_| "The certificate folder cannot be read.".to_owned())?;
    let mut found = Vec::new();
    for entry in entries.flatten().take(MAX_DIR_FILES) {
        let path = entry.path();
        let Ok(bytes) = check::read_capped(&path) else {
            continue;
        };
        if check::parse_certificates(&bytes).is_ok() {
            found.push(bytes);
        }
    }
    Ok(found)
}

static CURRENT: RwLock<Option<Arc<NetworkSettings>>> = RwLock::new(None);
static ROUTE_VERIFIED: AtomicBool = AtomicBool::new(false);

/// Fixed reason for refusing a key-bearing request after the saved route failed verification.
pub const REJECTED_SETTINGS_REASON: &str = "Vibe Work could not verify the saved network settings. Open Settings > Network, save the settings again, then try again.";

/// Shared reason code for an unreachable proxy selected by the app.
pub const PROXY_UNREACHABLE_CODE: &str = "vibe_work_proxy_unreachable";

/// Short proxy diagnosis for the live recording status, where the microphone keeps running.
pub const PROXY_UNREACHABLE_SUMMARY: &str = "Vibe Work could not reach the proxy.";

/// Shared user-facing explanation for a confirmed failure to reach the proxy.
pub const PROXY_UNREACHABLE_REASON: &str = "Vibe Work could not reach the proxy. Your saved messages are kept. Check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then try again.";

/// Sets the settings every client built from now on uses. Update checks wait for the key service
/// to accept this snapshot as the user's route.
pub fn set_current(settings: NetworkSettings) {
    ROUTE_VERIFIED.store(false, Ordering::SeqCst);
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(settings));
}

/// The key service calls this only after it has decided whether the saved Network record is
/// usable. A locked or rejected record cannot authorize an update through a different route.
pub fn authorize_update_route(accepted: bool) {
    ROUTE_VERIFIED.store(accepted, Ordering::SeqCst);
}

/// The settings clients are built with (empty until [`set_current`] ran).
#[must_use]
pub fn current() -> Arc<NetworkSettings> {
    CURRENT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}

#[cfg(test)]
tokio::task_local! {
    /// Test-only stand-in for the rejected state, scoped to one test's own tasks. Library tests run in parallel in one
    /// process; a test that rejected the route through the process-wide settings would also reject (or be un-rejected
    /// by) every other test that sends at that moment.
    pub(crate) static TEST_KEY_TRAFFIC_REJECTED: Arc<AtomicBool>;
}

/// Admission check for key-bearing sends, including clients retained after a failed rebuild.
#[must_use]
pub fn key_traffic_rejected() -> bool {
    #[cfg(test)]
    if let Ok(rejected) = TEST_KEY_TRAFFIC_REJECTED.try_with(|flag| flag.load(Ordering::SeqCst)) {
        return rejected;
    }
    current().key_traffic_blocked
}

/// Where the core keeps the settings saved in Settings > Network: a file of its own in the app's data folder, next to
/// its other settings (the core writes it user-only, and never reads Vibe's `.env`; see the module docs).
#[must_use]
pub fn settings_file(app_data: &Path) -> PathBuf {
    app_data.join("network").join("settings.json")
}

/// Verifies the core's settings record before applying it, lets the trusted process environment win per key,
/// and makes the result current before any key-bearing client is constructed.
#[must_use]
pub fn load_for_launch(file: &Path, key: Option<&NetworkMacKey>) -> LoadedSettings {
    let mut loaded = read_settings(file, key);
    let saved = if loaded.rejected {
        loaded.settings.clone().block_key_traffic()
    } else {
        loaded.settings.clone()
    };
    install_for_launch(&saved, &NetworkSettings::from_environment());
    loaded.settings = (*current()).clone();
    loaded
}

/// Installs the key service's current settings after it replaced vault references with local
/// forwarder addresses. The key service then authorizes or refuses the update route.
pub fn install_for_launch(saved: &NetworkSettings, environment: &NetworkSettings) {
    #[cfg(feature = "proxy-transports")]
    guard::set(saved, environment);
    let effective = NetworkSettings::effective(saved, environment);
    tracing::info!(settings = ?effective, "network settings loaded");
    set_current(effective.clone());
}

#[cfg(test)]
mod wording_tests {
    /// Realtime and cleanup may have sent earlier chunks or attempts; the reason must not deny that.
    #[test]
    fn the_rejected_settings_reason_says_what_happened_and_what_to_do() {
        assert_eq!(
            super::REJECTED_SETTINGS_REASON,
            "Vibe Work could not verify the saved network settings. Open Settings > Network, save the settings again, then try again."
        );
    }
}
