//! The shared HTTPS client: on Linux rustls with the `ring` provider (installed once per process)
//! and the OS trust store; on Windows and macOS the OS TLS stack (native-tls). The proxy and certificate settings of
//! `network` (the ones saved in Settings > Network) are applied to every client built here; unconfigured Windows/macOS
//! routes use the app-owned native proxy relay. A 10 s connect timeout and no overall timeout (model streams can run for
//! minutes; callers add their own). **Neither client follows redirects**: every caller sends
//! the key, and a 3xx must never carry it, or the request, to another place.
//!
//! Depends on: reqwest, rustls, `network`. Called by: vw-keys (key test call, OCR, speech), vw-keyproxy.

use std::time::Duration;

/// The client could not be built (TLS setup failed).
#[derive(Debug, thiserror::Error)]
#[error("could not set up HTTPS: {0}")]
pub struct ClientError(pub String);

/// A new HTTPS client for the core's own key-bearing calls (key test, OCR, speech). Cheap to clone; keep
/// one per component. It never follows a redirect: a 3xx comes back as a status, which the callers turn
/// into an "unexpected status" error (before reqwest followed and only dropped the key on
/// a cross-host hop).
///
/// # Errors
/// [`ClientError`] when TLS cannot be set up (no usable trust store).
pub fn https_client() -> Result<reqwest::Client, ClientError> {
    build(reqwest::redirect::Policy::none(), false)
}

/// HTTPS client for the signed update manifests. Every new socket rechecks the authenticated
/// launch route, so an update cannot outlive a vault or relay transition.
///
/// # Errors
/// [`ClientError`] when TLS cannot be set up.
pub fn update_https_client() -> Result<reqwest::Client, ClientError> {
    build(reqwest::redirect::Policy::none(), true)
}

/// The model proxy's client: the same settings as [`https_client`] (it never follows a redirect). A 3xx
/// goes back to Vibe unchanged, so the real key is only ever sent to the host the proxy chose (reqwest
/// would drop `Authorization` on a cross-host hop, but the proxy must not rely on that).
///
/// # Errors
/// [`ClientError`] when TLS cannot be set up.
pub fn proxy_client() -> Result<reqwest::Client, ClientError> {
    build(reqwest::redirect::Policy::none(), false)
}

/// A key-bearing client that is built again when the network settings change in a run (they are applied after a
/// vault unlock when the start could not check them). Clones share the slot.
#[derive(Clone)]
pub struct ClientSlot(std::sync::Arc<std::sync::RwLock<ClientState>>);

struct ClientState {
    client: reqwest::Client,
    settings: std::sync::Arc<crate::network::NetworkSettings>,
    owner: Option<crate::network::SystemProxyLease>,
    check_current_route: bool,
}

impl ClientSlot {
    /// A slot with a [`proxy_client`].
    ///
    /// # Errors
    /// [`ClientError`] when TLS cannot be set up.
    pub fn new() -> Result<Self, ClientError> {
        Self::from_settings(crate::network::current(), None, false)
    }

    /// App requests can keep a client clone for multiple steps. Each new connection checks that
    /// the key service's current route still matches the clone's snapshot.
    ///
    /// # Errors
    /// [`ClientError`] when TLS cannot be set up.
    pub fn new_for_app_requests() -> Result<Self, ClientError> {
        Self::from_settings(crate::network::current(), None, true)
    }

    /// A model proxy slot bound to its own relay even when another service starts later.
    ///
    /// # Errors
    /// [`ClientError`] when TLS cannot be set up.
    pub fn new_for_owner(owner: crate::network::SystemProxyLease) -> Result<Self, ClientError> {
        Self::from_settings(crate::network::current(), Some(owner), false)
    }

    fn from_settings(
        settings: std::sync::Arc<crate::network::NetworkSettings>,
        owner: Option<crate::network::SystemProxyLease>,
        check_current_route: bool,
    ) -> Result<Self, ClientError> {
        let client = build_with_settings(
            &settings,
            reqwest::redirect::Policy::none(),
            false,
            check_current_route,
            owner.as_ref(),
        )?;
        Ok(Self(std::sync::Arc::new(std::sync::RwLock::new(
            ClientState {
                client,
                settings,
                owner,
                check_current_route,
            },
        ))))
    }

    /// The client now (requests already sent keep the one they started with).
    #[must_use]
    pub fn get(&self) -> reqwest::Client {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client
            .clone()
    }

    /// Select a model client and its matching settings together. An owned slot can see the new
    /// route before Save has rebuilt it, so build from the published settings for this request.
    ///
    /// # Errors
    /// [`ClientError`] when the newly published route's TLS cannot be set up.
    pub fn model_client(
        &self,
    ) -> Result<
        (
            reqwest::Client,
            std::sync::Arc<crate::network::NetworkSettings>,
        ),
        ClientError,
    > {
        let state = self
            .0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(owner) = &state.owner {
            let settings = crate::network::current();
            if settings != state.settings {
                let owner = owner.clone();
                drop(state);
                let client = build_with_settings(
                    &settings,
                    reqwest::redirect::Policy::none(),
                    false,
                    false,
                    Some(&owner),
                )?;
                return Ok((client, settings));
            }
        }
        Ok((state.client.clone(), state.settings.clone()))
    }

    /// The exact settings snapshot that built the current client, including trust roots.
    #[must_use]
    pub fn settings(&self) -> std::sync::Arc<crate::network::NetworkSettings> {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .settings
            .clone()
    }

    /// Builds the client again with the current network settings; on an error the old client stays.
    ///
    /// # Errors
    /// [`ClientError`] when TLS cannot be set up.
    pub fn rebuild(&self) -> Result<(), ClientError> {
        let settings = crate::network::current();
        let (owner, check_current_route) = {
            let current = self
                .0
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (current.owner.clone(), current.check_current_route)
        };
        let client = build_with_settings(
            &settings,
            reqwest::redirect::Policy::none(),
            false,
            check_current_route,
            owner.as_ref(),
        )?;
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = ClientState {
            client,
            settings,
            owner,
            check_current_route,
        };
        Ok(())
    }
}

/// A client builder with this crate's TLS setup and nothing else (the capture's media fetcher adds its
/// own resolver, redirect and proxy rules).
pub fn tls_builder() -> reqwest::ClientBuilder {
    #[cfg(target_os = "linux")]
    {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder().tls_backend_rustls()
    }
    #[cfg(not(target_os = "linux"))]
    {
        reqwest::Client::builder().tls_backend_native()
    }
}

fn build(
    redirects: reqwest::redirect::Policy,
    update: bool,
) -> Result<reqwest::Client, ClientError> {
    let settings = crate::network::current();
    build_with_settings(&settings, redirects, update, false, None)
}

fn build_with_settings(
    settings: &crate::network::NetworkSettings,
    redirects: reqwest::redirect::Policy,
    update: bool,
    check_current_route: bool,
    owner: Option<&crate::network::SystemProxyLease>,
) -> Result<reqwest::Client, ClientError> {
    #[cfg(target_os = "linux")]
    let builder = {
        // Installing fails only when a provider is already installed (by us earlier or another
        // crate); either way a default exists afterwards, which is all reqwest needs.
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder().tls_backend_rustls()
    };
    #[cfg(not(target_os = "linux"))]
    let builder = reqwest::Client::builder().tls_backend_native();
    // The saved proxy and certificates (Settings > Network); read when the client is built, so a client keeps the
    // settings of the moment it was made.
    let builder = if update {
        settings.apply_update(builder)
    } else if let Some(owner) = owner {
        settings.guard_current_route(owner.apply_legacy_model(settings, builder), false)
    } else if check_current_route {
        settings.apply_current_route(builder, false)
    } else {
        settings.apply(builder)
    };
    builder
        .redirect(redirects)
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
        .map_err(|e| ClientError(e.to_string()))
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
