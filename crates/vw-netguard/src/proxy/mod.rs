//! Optional system/PAC proxy transports. Called only after decide has checked every destination address.
//! Depends on the OS resolver in vw-platform, hyper-util matching and TLS/SOCKS transports. Settings win;
//! only an explicit DIRECT permits direct fallback. No destination hostname is sent in a proxy handshake.
mod error;
pub mod lookup_notice;
mod route;
mod socks;
mod transport;

use crate::stream::Stream;
pub use error::{Error, PROXY_LOOKUP_FAILED};
use hyper_util::client::proxy::matcher::Matcher;
pub use route::pac_routes;
pub(crate) use route::{Kind, Route};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;

/// The OS-owned PAC/system lookup. Receives only destinations already accepted by the guard.
/// Return proxy URLs in fallback order; `direct://` is the sole direct spelling. Never evaluate JS in the guard.
pub trait ProxyResolver: Send + Sync {
    /// Resolve an allowed URL. Errors must not contain configuration or credentials.
    ///
    /// # Errors
    /// A fixed failure when discovery cannot produce a trustworthy list.
    fn resolve(&self, url: &str) -> Result<Vec<String>, Error>;
}

/// The route of a successful connection, without its endpoint or credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsedRoute {
    /// The checked destination was reached directly.
    Direct,
    /// A proxy accepted the checked destination.
    Proxy,
}
static LOOKUPS: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
struct System;
impl ProxyResolver for System {
    fn resolve(&self, url: &str) -> Result<Vec<String>, Error> {
        vw_platform::proxy::resolve(url).map_err(|_| Error::Discovery)
    }
}

fn system_resolver() -> &'static Arc<dyn ProxyResolver> {
    static SYSTEM: std::sync::OnceLock<Arc<dyn ProxyResolver>> = std::sync::OnceLock::new();
    SYSTEM.get_or_init(|| Arc::new(System))
}

async fn lookup_routes(
    resolver: Arc<dyn ProxyResolver>,
    target: url::Url,
    generation: Option<u64>,
) -> Result<Vec<Option<Route>>, Error> {
    let routes = resolve_routes(resolver, target.clone()).await;
    if let Some(generation) = generation {
        lookup_notice::observe(
            generation,
            target,
            routes.as_ref().map(|_| ()).map_err(|error| *error),
        );
    }
    routes
}

async fn resolve_routes(
    resolver: Arc<dyn ProxyResolver>,
    target: url::Url,
) -> Result<Vec<Option<Route>>, Error> {
    // Existing guard connection slots bound the async waiters. A normal page can need more than four
    // lookups, so wait within the same deadline instead of rejecting its fifth connection. Timed-out native
    // work retains its permit; repeated bad PAC requests cannot grow an unbounded blocking queue.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let slots = LOOKUPS.get_or_init(|| Arc::new(Semaphore::new(4))).clone();
    let permit = tokio::time::timeout_at(deadline, slots.acquire_owned())
        .await
        .map_err(|_| Error::Discovery)?
        .map_err(|_| Error::Discovery)?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // A native library may not support cancellation. Detached, bounded OS workers let runtime shutdown
    // finish even if a bad PAC never returns; the worker keeps its permit until it actually exits.
    std::thread::Builder::new()
        .name("system-proxy".to_owned())
        .spawn(move || {
            let _permit = permit;
            let _ = sender.send(resolver.resolve(target.as_str()));
        })
        .map_err(|_| Error::Discovery)?;
    let values = tokio::time::timeout_at(deadline, receiver)
        .await
        .map_err(|_| Error::Discovery)?
        .map_err(|_| Error::Discovery)??;
    if values.is_empty() || values.len() > 32 {
        return Err(Error::Configuration);
    }
    values
        .iter()
        .map(|value| {
            if value == "direct://" {
                Ok(None)
            } else {
                Route::parse(value).map(Some)
            }
        })
        .collect()
}

/// Upstream settings; Debug never exposes endpoints or credentials.
pub struct Upstream {
    http: Option<String>,
    https: Option<String>,
    all: Option<String>,
    bypass: Matcher,
    bypass_value: String,
    proxy_disabled: bool,
    resolver: Option<Arc<dyn ProxyResolver>>,
    roots: Vec<Vec<u8>>,
    proxy_roots: std::collections::BTreeMap<String, Vec<Vec<u8>>>,
    last_success: AtomicU8,
}
impl std::fmt::Debug for Upstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upstream").finish_non_exhaustive()
    }
}
impl Upstream {
    /// Full routing identity; runtime diagnostics and successful connections are retained on an unchanged save.
    pub(crate) fn same_configuration(&self, other: &Self) -> bool {
        self.http == other.http
            && self.https == other.https
            && self.all == other.all
            && self.bypass_value == other.bypass_value
            && self.proxy_disabled == other.proxy_disabled
            && self.roots == other.roots
            && self.proxy_roots == other.proxy_roots
            && match (&self.resolver, &other.resolver) {
                (None, None) => true,
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                _ => false,
            }
    }

    /// Whether any Settings or environment proxy endpoint is configured. A model pool
    /// requires absence across all schemes, even if this destination would bypass one.
    pub(crate) fn has_manual_proxy(&self) -> bool {
        self.http.is_some() || self.https.is_some() || self.all.is_some()
    }

    /// The last successful route on this upstream, if any.
    #[must_use]
    pub fn last_route(&self) -> Option<UsedRoute> {
        match self.last_success.load(Ordering::Relaxed) {
            1 => Some(UsedRoute::Direct),
            2 => Some(UsedRoute::Proxy),
            _ => None,
        }
    }

    pub(crate) fn uses_system_for(&self, scheme: &str) -> bool {
        if self.proxy_disabled || self.resolver.is_none() || self.all.is_some() {
            return false;
        }
        match scheme {
            "http" => self.http.is_none(),
            "https" => self.https.is_none(),
            _ => false,
        }
    }

    /// Whether a valid configured proxy matches this URL after its bypass list.
    ///
    /// # Errors
    /// Invalid configured endpoints cannot silently become DIRECT.
    pub fn configured_proxy_for(&self, url: &url::Url) -> Result<bool, Error> {
        let uri = url.as_str().parse().map_err(|_| Error::Configuration)?;
        if self.bypass.intercept(&uri).is_none() {
            return Ok(false);
        }
        let configured = match url.scheme() {
            "http" => &self.http,
            "https" => &self.https,
            _ => return Ok(false),
        };
        if let Some(raw) = configured.as_ref().or(self.all.as_ref()) {
            Route::parse(raw)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Explicit Settings values. Unset schemes connect directly unless a system resolver is supplied.
    #[must_use]
    pub fn from_values(
        http: Option<&str>,
        https: Option<&str>,
        all: Option<&str>,
        no: Option<&str>,
    ) -> Self {
        let value = |v: Option<&str>| {
            v.map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Self {
            http: value(http),
            https: value(https),
            all: value(all),
            bypass: Matcher::builder()
                .all("http://bypass.invalid")
                .no(no.unwrap_or_default())
                .build(),
            bypass_value: no.unwrap_or_default().to_owned(),
            proxy_disabled: false,
            resolver: None,
            roots: Vec::new(),
            proxy_roots: std::collections::BTreeMap::new(),
            last_success: AtomicU8::new(0),
        }
    }
    /// Process proxy environment first, then native OS configuration/PAC for unconfigured schemes.
    #[must_use]
    pub fn system() -> Self {
        let env = |key: &str| {
            std::env::var(key.to_ascii_lowercase())
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| std::env::var(key).ok())
        };
        Self::from_values(
            env("HTTP_PROXY").as_deref(),
            env("HTTPS_PROXY").as_deref(),
            env("ALL_PROXY").as_deref(),
            env("NO_PROXY").as_deref(),
        )
        .with_system_resolver()
    }
    /// No proxy; does not consult the environment or desktop.
    #[must_use]
    pub fn none() -> Self {
        Self::from_values(None, None, None, None)
    }
    /// The person disabled both configured and automatic proxies in Settings.
    /// Checked destination and listener policies still apply.
    #[must_use]
    pub fn without_proxy() -> Self {
        Self {
            proxy_disabled: true,
            ..Self::none()
        }
    }

    pub(crate) fn proxy_disabled(&self) -> bool {
        self.proxy_disabled
    }

    /// Native resolver (or a deterministic test stub), consulted only when Settings have no applicable proxy.
    #[must_use]
    pub fn with_resolver(mut self, resolver: Arc<dyn ProxyResolver>) -> Self {
        self.resolver = Some(resolver);
        self
    }
    /// Use the native resolver for schemes with no Settings proxy.
    #[must_use]
    pub fn with_system_resolver(self) -> Self {
        self.with_resolver(system_resolver().clone())
    }
    /// Extra trusted DER certificates from verified Settings snapshots; never rereads saved paths.
    #[must_use]
    pub fn with_certificates(mut self, roots: Vec<Vec<u8>>) -> Self {
        self.roots = roots;
        self
    }

    /// TLS roots bound to an individual configured proxy credential. These replace the shared extra roots for that route.
    #[must_use]
    pub fn with_proxy_certificates(
        mut self,
        roots: std::collections::BTreeMap<String, Vec<Vec<u8>>>,
    ) -> Self {
        self.proxy_roots = roots;
        self
    }

    #[cfg(test)]
    async fn routes(&self, url: &url::Url) -> Result<Vec<Option<Route>>, Error> {
        self.routes_with_system_url(url, url).await
    }

    async fn routes_with_system_url(
        &self,
        url: &url::Url,
        native_lookup_url: &url::Url,
    ) -> Result<Vec<Option<Route>>, Error> {
        let uri = url.as_str().parse().map_err(|_| Error::Configuration)?;
        if self.proxy_disabled || self.bypass.intercept(&uri).is_none() {
            return Ok(vec![None]);
        }
        let configured = if url.scheme() == "https" {
            &self.https
        } else {
            &self.http
        };
        if let Some(raw) = configured.as_ref().or(self.all.as_ref()) {
            // Validate before matching: an unsupported/malformed configured proxy is never silently DIRECT.
            let mut route = Route::parse(raw)?;
            let key = if configured.is_some() {
                if url.scheme() == "https" {
                    "HTTPS_PROXY"
                } else {
                    "HTTP_PROXY"
                }
            } else {
                "ALL_PROXY"
            };
            route.roots = self.proxy_roots.get(key).cloned();
            return Ok(vec![Some(route)]);
        }
        let Some(resolver) = &self.resolver else {
            return Ok(vec![None]);
        };
        let mut target = native_lookup_url.clone();
        let _ = target.set_username("");
        let _ = target.set_password(None);
        target.set_fragment(None);
        let generation = Arc::ptr_eq(resolver, system_resolver()).then(lookup_notice::generation);
        lookup_routes(resolver.clone(), target, generation).await
    }

    #[cfg(test)]
    pub(crate) async fn open(
        &self,
        url: &url::Url,
        tunnel: bool,
        checked: &[SocketAddr],
    ) -> Result<(Stream, Option<Route>), Error> {
        self.open_with_system_url(url, url, tunnel, checked).await
    }

    /// Open using the routing URL for Settings and a possibly distinct URL for native discovery.
    /// A direct stream that only the system route decided (no Settings proxy, not bypassed) follows the
    /// refresh hold of Windows proxy detection, whichever guard opens it: the host's relay or the built-in browser.
    pub(crate) async fn open_with_system_url(
        &self,
        routing_url: &url::Url,
        native_lookup_url: &url::Url,
        tunnel: bool,
        checked: &[SocketAddr],
    ) -> Result<(Stream, Option<Route>), Error> {
        #[cfg(any(windows, test))]
        let hold = {
            let uri = routing_url
                .as_str()
                .parse()
                .map_err(|_| Error::Configuration)?;
            (self.uses_system_for(routing_url.scheme()) && self.bypass.intercept(&uri).is_some())
                .then(|| crate::route_hold::global().permit())
        };
        let routes = self
            .routes_with_system_url(routing_url, native_lookup_url)
            .await?;
        let fallback_list = routes.len() > 1;
        let mut last = Error::Unreachable;
        for route in routes {
            for addr in checked {
                let result = tokio::time::timeout(Duration::from_secs(15), async {
                    if let Some(proxy) = &route {
                        // Keep the existing HTTP absolute-form path for a single manual HTTP proxy.
                        let absolute = !tunnel && !fallback_list && proxy.kind == Kind::Http;
                        let stream = transport::open(
                            proxy,
                            *addr,
                            proxy.roots.as_deref().unwrap_or(&self.roots),
                            !absolute,
                        )
                        .await?;
                        Ok((stream, if absolute { route.clone() } else { None }))
                    } else {
                        #[cfg(any(windows, test))]
                        if let Some(permit) = &hold {
                            return permit
                                .clone()
                                .connect(*addr)
                                .await
                                .map(|stream| (stream, None))
                                .map_err(|error| {
                                    if crate::route_hold::withdrawn(&error) {
                                        Error::RouteChanged
                                    } else {
                                        Error::Unreachable
                                    }
                                });
                        }
                        tokio::net::TcpStream::connect(addr)
                            .await
                            .map(|s| (Box::new(s) as Stream, None))
                            .map_err(|_| Error::Unreachable)
                    }
                })
                .await
                .unwrap_or(Err(Error::Timeout));
                match result {
                    Ok(connection) => {
                        self.last_success
                            .store(if route.is_some() { 2 } else { 1 }, Ordering::Relaxed);
                        return Ok(connection);
                    }
                    // A withdrawn route ends the attempt: this list was decided before the change.
                    Err(Error::RouteChanged) => return Err(Error::RouteChanged),
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }
}

/// Whether a connected proxy is on this computer; diagnostic only, never affects destination policy.
#[must_use]
pub fn on_this_computer(local: SocketAddr, peer: SocketAddr) -> bool {
    let ip = peer.ip();
    ip.is_loopback() || ip.is_unspecified() || ip == local.ip()
}
/// Replace an absolute HTTP target with its checked IP, retaining the original Host separately.
pub(crate) fn to_address(url: &url::Url, to: SocketAddr) -> Result<url::Url, String> {
    let mut out = url.clone();
    out.set_ip_host(to.ip())
        .map_err(|()| "The checked address is not valid.".to_owned())?;
    out.set_port(Some(to.port()))
        .map_err(|()| "The checked port is not valid.".to_owned())?;
    Ok(out)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "direct_hold_tests.rs"]
mod direct_hold_tests;
