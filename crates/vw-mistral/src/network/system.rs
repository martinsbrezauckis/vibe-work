//! Runtime-only automatic proxy relay for core clients. The key service supplies its owned listener;
//! saved settings and Vibe's writable files never supply this endpoint. Linux retains its existing routing.
use super::{NetworkSettings, with_loopback};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

static RELAY: RwLock<Option<Arc<Relay>>> = RwLock::new(None);
const NATIVE: bool = cfg!(any(windows, target_os = "macos"));

struct Relay {
    endpoint: String,
    active: AtomicBool,
}

/// The key service's runtime relay registration. Dropping it revokes retained clients too.
pub struct SystemProxy(Arc<Relay>);

/// A non-owning, exact relay identity captured with a service's model guard.
/// Dropping this handle does not revoke the owner's relay.
#[derive(Clone)]
pub struct SystemProxyLease(Arc<Relay>);

impl SystemProxy {
    /// Capture this exact relay for a model sender before another service can replace the
    /// process-wide registration.
    #[must_use]
    pub fn lease(&self) -> SystemProxyLease {
        SystemProxyLease(Arc::clone(&self.0))
    }

    /// Revoke this owner's clients and remove its endpoint if it is still current.
    pub fn clear(&self) {
        self.0.active.store(false, Ordering::SeqCst);
        clear_system_proxy_if(&self.0.endpoint);
    }
}

impl SystemProxyLease {
    /// Whether this service still owns a live relay. A stopped owner cannot pool a model route.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.0.active.load(Ordering::SeqCst)
    }

    /// Build against this owner's endpoint, even if another service registered afterward.
    pub fn apply_pooled_model(
        &self,
        settings: &NetworkSettings,
        builder: reqwest::ClientBuilder,
    ) -> reqwest::ClientBuilder {
        self.apply_pooled_with_native(settings, builder, NATIVE)
    }

    /// Build the service's legacy fresh-connection model client against the same owner.
    /// Other clients still use their existing process-wide route construction.
    pub fn apply_legacy_model(
        &self,
        settings: &NetworkSettings,
        builder: reqwest::ClientBuilder,
    ) -> reqwest::ClientBuilder {
        apply_relay_mode(settings, builder, Some(Arc::clone(&self.0)), NATIVE, false)
    }

    fn apply_pooled_with_native(
        &self,
        settings: &NetworkSettings,
        builder: reqwest::ClientBuilder,
        native: bool,
    ) -> reqwest::ClientBuilder {
        apply_relay_mode(settings, builder, Some(Arc::clone(&self.0)), native, true)
    }
}

impl Drop for SystemProxy {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Install the app-owned automatic proxy relay before constructing core clients.
/// Keep the returned owner until shutdown; an early startup error revokes it automatically.
#[must_use]
pub fn set_system_proxy(endpoint: String) -> SystemProxy {
    let relay = Arc::new(Relay {
        endpoint,
        active: AtomicBool::new(true),
    });
    *RELAY.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&relay));
    SystemProxy(relay)
}

/// Whether an update's HTTPS route is backed by verified launch settings and either a usable
/// manual proxy or the key service's live automatic relay.
#[must_use]
pub fn update_route_ready() -> bool {
    let verified = super::ROUTE_VERIFIED.load(Ordering::SeqCst);
    let settings = super::current();
    let relay = RELAY
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|relay| relay.active.load(Ordering::SeqCst));
    route_ready_for(&settings, verified, relay)
}

fn route_ready_for(settings: &NetworkSettings, verified: bool, relay: bool) -> bool {
    if !verified {
        return false;
    }
    if !settings.proxy_enabled() {
        return true;
    }
    if settings.https_proxy.is_some() || settings.all_proxy.is_some() {
        return manual_route_for(settings, "https");
    }
    relay
}

fn manual_route_for(settings: &NetworkSettings, scheme: &str) -> bool {
    match scheme {
        "http" if settings.http_proxy.is_some() => settings
            .http_proxy
            .as_ref()
            .is_some_and(|url| reqwest::Proxy::http(url).is_ok()),
        "https" if settings.https_proxy.is_some() => settings
            .https_proxy
            .as_ref()
            .is_some_and(|url| reqwest::Proxy::https(url).is_ok()),
        "http" | "https" => settings
            .all_proxy
            .as_ref()
            .is_some_and(|url| reqwest::Proxy::all(url).is_ok()),
        _ => false,
    }
}

/// Remove only the matching owner's endpoint, returning whether it was current.
pub fn clear_system_proxy_if(endpoint: &str) -> bool {
    let mut current = RELAY.write().unwrap_or_else(PoisonError::into_inner);
    if current
        .as_ref()
        .is_some_and(|relay| relay.endpoint == endpoint)
    {
        if let Some(relay) = current.take() {
            relay.active.store(false, Ordering::SeqCst);
        }
        true
    } else {
        false
    }
}

/// Fill only native automatic HTTP(S) routes, retaining manual endpoints and the local model bypass.
/// The result is runtime-only: never persist its local relay capability in saved settings.
#[must_use]
pub fn system_proxy_settings(settings: &NetworkSettings, endpoint: &str) -> NetworkSettings {
    project(settings, endpoint, NATIVE)
}

pub(super) fn apply(
    settings: &NetworkSettings,
    builder: reqwest::ClientBuilder,
) -> reqwest::ClientBuilder {
    let relay = RELAY.read().unwrap_or_else(PoisonError::into_inner).clone();
    apply_relay(settings, builder, relay, NATIVE)
}

fn apply_relay(
    settings: &NetworkSettings,
    builder: reqwest::ClientBuilder,
    relay: Option<Arc<Relay>>,
    native: bool,
) -> reqwest::ClientBuilder {
    apply_relay_mode(settings, builder, relay, native, false)
}

fn apply_relay_mode(
    settings: &NetworkSettings,
    builder: reqwest::ClientBuilder,
    relay: Option<Arc<Relay>>,
    native: bool,
    pooled: bool,
) -> reqwest::ClientBuilder {
    if !native || !settings.proxy_enabled() {
        return settings.apply_values(builder);
    }
    let Some(relay) = relay.filter(|_| {
        settings.all_proxy.is_none()
            && (settings.http_proxy.is_none() || settings.https_proxy.is_none())
    }) else {
        // Suppress reqwest's implicit system proxy here. Loopback is direct, configured manual
        // request types use their own proxy, and an automatic route needs the owned relay.
        let builder = settings.apply_values(builder.no_proxy());
        let settings = settings.clone();
        return builder.connector_layer(tower::filter::FilterLayer::new(move |request| {
            if direct_or_manual(&settings, &request) {
                Ok(request)
            } else {
                Err(std::io::Error::other("the system proxy route is not ready"))
            }
        }));
    };
    // Check before opening any new socket, including to a process that reused the old port.
    // The service also disables its guard to close existing pooled tunnels at teardown.
    // Each request opens a new relay connection and gets a fresh native route. HTTP/1 plus no
    // idle pool also keeps a concurrent request off an active HTTP/2 connection with an old route.
    let builder = if pooled {
        builder.http1_only()
    } else {
        builder.pool_max_idle_per_host(0).http1_only()
    };
    let manual = settings.clone();
    project(settings, &relay.endpoint, native)
        .apply_values(builder)
        .connector_layer(tower::filter::FilterLayer::new(move |request| {
            if relay.active.load(Ordering::SeqCst) || direct_or_manual(&manual, &request) {
                Ok(request)
            } else {
                Err(std::io::Error::other("the system proxy owner has stopped"))
            }
        }))
}

/// Reqwest's connector layer hides its URI in a Debug-only wrapper. Accept only the known
/// wrapper and a parsed HTTP(S) destination; an unknown representation stays closed. A selected
/// manual route reaches `apply_values`' fail-closed marker even if its address is malformed.
fn direct_or_manual(settings: &NetworkSettings, request: &impl std::fmt::Debug) -> bool {
    let shown = format!("{request:?}");
    let Some(uri) = shown
        .strip_prefix("Unnameable(")
        .and_then(|text| text.strip_suffix(')'))
    else {
        return false;
    };
    let Ok(url) = reqwest::Url::parse(uri) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "[::1]")
    });
    let configured_manual = match url.scheme() {
        "http" => settings.http_proxy.is_some() || settings.all_proxy.is_some(),
        "https" => settings.https_proxy.is_some() || settings.all_proxy.is_some(),
        _ => false,
    };
    loopback || configured_manual
}

fn project(settings: &NetworkSettings, endpoint: &str, native: bool) -> NetworkSettings {
    let mut projected = settings.clone();
    if !native || !settings.proxy_enabled() || settings.all_proxy.is_some() {
        return projected;
    }
    let mut filled = false;
    for key in ["HTTP_PROXY", "HTTPS_PROXY"] {
        if settings.get(key).is_none() {
            projected = projected.with(key, Some(endpoint.to_owned()));
            filled = true;
        }
    }
    if filled {
        projected.no_proxy = Some(with_loopback(
            settings.no_proxy.as_deref().unwrap_or_default(),
        ));
    }
    projected
}

#[cfg(test)]
#[path = "system_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "system_native_invalid_tests.rs"]
mod native_invalid_tests;
