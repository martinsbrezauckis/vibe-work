//! Native-route fingerprint checks and checked service streams for the host-owned relay.
//! Depends on the parent guard, proxy transports and the platform proxy snapshot. Called by
//! the guard accept loop and native service clients; route changes revoke existing streams.

use super::{Inner, ListenerScope, NetGuard, PoisonError, Who, lock};
#[cfg(feature = "proxy-transports")]
use std::sync::{Arc, Mutex};

/// Recheck the OS route independently of new accepts, revoking open tunnels when it changes.
#[cfg(feature = "proxy-transports")]
pub(super) fn watch_route<T, F>(
    previous: Arc<Mutex<Option<T>>>,
    enabled: tokio::sync::watch::Sender<bool>,
    read: F,
    active: impl Fn() -> bool + Send + Sync + 'static,
) -> tokio::task::JoinHandle<()>
where
    T: Eq + Send + 'static,
    F: Fn() -> Result<T, &'static str> + Send + Sync + 'static,
{
    let read = Arc::new(read);
    let active = Arc::new(active);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            interval.tick().await;
            let read = Arc::clone(&read);
            let active = Arc::clone(&active);
            #[cfg(windows)]
            {
                let worker_previous = Arc::clone(&previous);
                let worker_enabled = enabled.clone();
                if tokio::task::spawn_blocking(move || {
                    if active() {
                        poll_system_route(&worker_previous, &worker_enabled, || read());
                    }
                })
                .await
                .is_err()
                {
                    observe_system_route::<T>(&mut lock(&previous), Err("unavailable"), &enabled);
                }
            }
            #[cfg(not(windows))]
            {
                let next = tokio::task::spawn_blocking(move || active().then(|| read()))
                    .await
                    .unwrap_or(Some(Err("unavailable")));
                if let Some(next) = next {
                    observe_system_route(&mut lock(&previous), next, &enabled);
                }
            }
        }
    })
}

/// A native route admission captured before a model request or relay accept.
/// A changed watch means this epoch must no longer send or receive bytes.
#[cfg(feature = "proxy-transports")]
pub struct ModelRouteLease {
    /// Monotonic route generation observed by this request.
    pub epoch: u64,
    /// Whether this observation proves that no proxy or PAC is configured.
    pub direct: bool,
    /// Revocation signal shared with older relay tunnels.
    pub changed: tokio::sync::watch::Receiver<bool>,
}

#[cfg(feature = "proxy-transports")]
#[derive(Default)]
pub(crate) struct RouteState {
    last: Option<vw_platform::proxy::ProxyObservation>,
    epoch: u64,
}

/// A service stream was refused before opening, or its selected route failed.
#[cfg(feature = "proxy-transports")]
#[derive(Debug, thiserror::Error)]
pub enum ServiceStreamError {
    /// The guard's checked-address policy refused the target.
    #[error("{0}")]
    Refused(String),
    /// A proxy or direct route failed with the guard's fixed, credential-free reason.
    #[error("{0}")]
    Route(crate::upstream::Error),
}

impl Inner {
    /// A fresh native snapshot is required before each host-owned relay connection. A change
    /// revokes older tunnels via the same watch used for vault shutdown; a failed read closes
    /// them and refuses this connection without guessing DIRECT.
    #[cfg(feature = "proxy-transports")]
    pub(crate) fn native_route_ready(&self) -> bool {
        self.native_route_lease().is_ok()
    }

    #[cfg(feature = "proxy-transports")]
    pub(crate) fn native_route_lease(&self) -> Result<ModelRouteLease, &'static str> {
        if !self.system_client_mode
            || self
                .proxy_disabled
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(ModelRouteLease {
                epoch: 0,
                direct: false,
                changed: self.system_changed.subscribe(),
            });
        }
        let mut state = lock(&self.route_state);
        #[cfg(windows)]
        let mut watched = lock(&self.system_proxy_fingerprint);
        let next = vw_platform::proxy::observe();
        let different = next
            .as_ref()
            .is_ok_and(|next| state.last.as_ref().is_some_and(|old| old != next));
        if different || next.is_err() {
            state.epoch = state.epoch.wrapping_add(1);
        }
        let direct = next
            .as_ref()
            .is_ok_and(vw_platform::proxy::ProxyObservation::global_direct);
        #[cfg(windows)]
        let ready = observe_admitted_route(
            &mut state.last,
            next,
            &mut watched,
            &self.system_changed,
            vw_platform::proxy::ProxyObservation::watcher_fingerprint,
        );
        #[cfg(not(windows))]
        let ready = observe_system_route(&mut state.last, next, &self.system_changed);
        if !ready {
            return Err("The system proxy route is not ready.");
        }
        let mut changed = self.system_changed.subscribe();
        changed.borrow_and_update();
        Ok(ModelRouteLease {
            epoch: state.epoch,
            direct,
            changed,
        })
    }

    #[cfg(feature = "proxy-transports")]
    pub(crate) fn bump_route_epoch(&self) {
        let mut state = lock(&self.route_state);
        state.epoch = state.epoch.wrapping_add(1);
    }

    #[cfg(feature = "proxy-transports")]
    pub(crate) fn revoke_route(&self) {
        self.bump_route_epoch();
        let active = *self.system_changed.borrow();
        self.system_changed.send_replace(active);
    }
}

#[cfg(all(feature = "proxy-transports", any(windows, test)))]
fn observe_admitted_route<T: Eq, F>(
    previous: &mut Option<T>,
    next: Result<T, &'static str>,
    watched: &mut Option<F>,
    enabled: &tokio::sync::watch::Sender<bool>,
    project: impl FnOnce(&T) -> F,
) -> bool {
    if let Ok(observation) = &next {
        *watched = Some(project(observation));
    }
    observe_system_route(previous, next, enabled)
}

#[cfg(all(feature = "proxy-transports", any(windows, test)))]
fn poll_system_route<T: Eq>(
    previous: &Mutex<Option<T>>,
    enabled: &tokio::sync::watch::Sender<bool>,
    read: impl FnOnce() -> Result<T, &'static str>,
) -> bool {
    // Admission uses the same mutex through snapshot publication and lease creation.
    // An older in-flight poll must finish before that newer admission can publish.
    let mut previous = lock(previous);
    let next = read();
    observe_system_route(&mut previous, next, enabled)
}

#[cfg(feature = "proxy-transports")]
fn observe_system_route<T: Eq>(
    previous: &mut Option<T>,
    next: Result<T, &'static str>,
    enabled: &tokio::sync::watch::Sender<bool>,
) -> bool {
    let Ok(next) = next else {
        let active = *enabled.borrow();
        enabled.send_replace(active);
        return false;
    };
    let changed = previous.as_ref().is_some_and(|old| old != &next);
    *previous = Some(next);
    if changed {
        let active = *enabled.borrow();
        enabled.send_replace(active);
    }
    true
}

#[cfg(all(windows, feature = "proxy-transports"))]
fn windows_refresh_guards() -> &'static std::sync::Mutex<Vec<std::sync::Weak<Inner>>> {
    static GUARDS: std::sync::OnceLock<std::sync::Mutex<Vec<std::sync::Weak<Inner>>>> =
        std::sync::OnceLock::new();
    GUARDS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

#[cfg(all(windows, feature = "proxy-transports"))]
fn register_windows_refresh_guard(inner: &std::sync::Arc<Inner>) {
    let mut guards = lock(windows_refresh_guards());
    guards.retain(|weak| weak.strong_count() > 0);
    if !guards.iter().any(|weak| {
        weak.upgrade()
            .is_some_and(|guard| std::sync::Arc::ptr_eq(&guard, inner))
    }) {
        guards.push(std::sync::Arc::downgrade(inner));
    }
}

#[cfg(all(windows, feature = "proxy-transports"))]
fn revoke_windows_refresh_guards() {
    crate::route_hold::global().revoke();
    let live = {
        let mut guards = lock(windows_refresh_guards());
        let mut live = Vec::with_capacity(guards.len());
        guards.retain(|weak| {
            if let Some(inner) = weak.upgrade() {
                live.push(inner);
                true
            } else {
                false
            }
        });
        live
    };
    for inner in live {
        inner.revoke_route();
    }
}

impl NetGuard {
    #[cfg(feature = "proxy-transports")]
    pub(crate) fn spawn_route_watcher(&self) {
        let guard = Arc::downgrade(&self.inner);
        lock(&self.inner.tasks).push(watch_route(
            std::sync::Arc::clone(&self.inner.system_proxy_fingerprint),
            self.inner.system_changed.clone(),
            vw_platform::proxy::fingerprint,
            move || {
                guard.upgrade().is_some_and(|inner| {
                    !inner
                        .proxy_disabled
                        .load(std::sync::atomic::Ordering::Acquire)
                })
            },
        ));
    }

    /// Keep a recent negative `WinHTTP` discovery entry warm off the request path.
    #[cfg(all(windows, feature = "proxy-transports"))]
    pub(crate) fn spawn_windows_refresh(&self) {
        if !self.inner.system_client_mode {
            return;
        }
        register_windows_refresh_guard(&self.inner);
        let weak = std::sync::Arc::downgrade(&self.inner);
        let task = tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let Some(inner) = weak.upgrade() else { break };
                let enabled = *inner.enabled.borrow()
                    && !inner
                        .proxy_disabled
                        .load(std::sync::atomic::Ordering::Acquire);
                if enabled
                    && tokio::task::spawn_blocking(move || {
                        let mut hold = None;
                        vw_platform::proxy::refresh_discovery_if_due(
                            |held| {
                                if held {
                                    hold = Some(crate::route_hold::global().hold());
                                } else {
                                    drop(hold.take());
                                }
                            },
                            revoke_windows_refresh_guards,
                        )
                    })
                    .await
                    .unwrap_or(false)
                {
                    let _ = inner.native_route_lease();
                }
            }
        });
        super::lock(&self.inner.tasks).push(task);
    }

    /// Check the model relay's local route immediately before a request. Linux keeps its
    /// existing path; native callers must hold the returned lease through the response.
    ///
    /// # Errors
    /// The native route cannot be observed, or this listener is unavailable.
    #[cfg(feature = "proxy-transports")]
    pub fn model_route_admission(&self) -> Result<Option<ModelRouteLease>, &'static str> {
        if !cfg!(any(windows, target_os = "macos")) {
            return Ok(None);
        }
        if !self.inner.system_client_mode || !*self.inner.enabled.borrow() {
            return Err("The network connection is unavailable.");
        }
        let mut lease = self.inner.native_route_lease()?;
        let upstream = self
            .inner
            .upstream
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if upstream.has_manual_proxy() {
            lease.direct = false;
        }
        Ok(Some(lease))
    }

    /// Opens a checked byte stream for a host-owned service request. The caller keeps the original
    /// host for TLS verification; the proxy receives only a checked IP. Disabling this guard closes
    /// the stream, as it does for HTTP tunnels.
    ///
    /// # Errors
    /// A policy refusal or the selected route's fixed error, never a direct retry after a proxy failure.
    #[cfg(feature = "proxy-transports")]
    pub async fn open_service_stream(
        &self,
        request: &url::Url,
    ) -> Result<
        impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        ServiceStreamError,
    > {
        use crate::decide::decide_for;
        use crate::guard::ServiceStreamError::{Refused, Route};
        use tokio::io::copy_bidirectional;

        if !self.inner.system_client_mode || !*self.inner.enabled.borrow() {
            return Err(Refused("The network connection is unavailable.".to_owned()));
        }
        let secure = match request.scheme() {
            "https" | "wss" => true,
            "http" | "ws" => false,
            _ => return Err(Refused("The address is not valid.".to_owned())),
        };
        let host = request
            .host_str()
            .ok_or_else(|| Refused("The address has no host.".to_owned()))?;
        let port = request
            .port_or_known_default()
            .ok_or_else(|| Refused("The address has no port.".to_owned()))?;
        let mut enabled = self.inner.enabled.subscribe();
        enabled.borrow_and_update();
        let slot = self
            .inner
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| Refused("Too many network connections.".to_owned()))?;
        let scope = ListenerScope {
            inner: self.inner.clone(),
            who: Who::Nobody,
            system_client: true,
        };
        let addresses = decide_for(
            self.inner.resolver.as_ref(),
            &scope,
            host,
            port,
            None,
            false,
            secure,
        )
        .await
        .map_err(Refused)?;
        let mut url = request.clone();
        url.set_scheme(if secure { "https" } else { "http" })
            .map_err(|()| Refused("The address is not valid.".to_owned()))?;
        let upstream = self
            .inner
            .upstream
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let uses_system = upstream.uses_system_for(url.scheme());
        if uses_system && !self.inner.native_route_ready() {
            return Err(Refused("The system proxy route is not ready.".to_owned()));
        }
        let mut route_changed = self.inner.system_changed.subscribe();
        route_changed.borrow_and_update();
        let (mut target, _) = upstream
            .open_with_system_url(&url, &url, true, &addresses)
            .await
            .map_err(|error| {
                self.inner.record(None, host, port, error.outcome());
                Route(error)
            })?;
        if enabled.has_changed().unwrap_or(true)
            || !*enabled.borrow()
            || (uses_system && route_changed.has_changed().unwrap_or(true))
        {
            return Err(Refused("The network connection is unavailable.".to_owned()));
        }
        let (client, mut bridge) = tokio::io::duplex(32 * 1024);
        let owner = self.inner.clone();
        tokio::spawn(async move {
            let _owner = owner;
            let _slot = slot;
            tokio::select! {
                biased;
                _ = enabled.changed() => {},
                _ = route_changed.changed(), if uses_system => {},
                _ = copy_bidirectional(&mut bridge, &mut target) => {},
            }
        });
        Ok(client)
    }
}

#[cfg(test)]
#[path = "guard_route_tests.rs"]
mod native_route_tests;
