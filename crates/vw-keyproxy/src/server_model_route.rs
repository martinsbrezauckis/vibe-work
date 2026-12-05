//! Private model-only sender. Four single-flight clients may reuse one idle tunnel each;
//! busy slots overflow to the existing fresh-connection client.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::ModelRouteCheck;
use tokio::sync::OwnedMutexGuard;
use vw_netguard::ModelRouteLease;

const POOLED_SLOTS: usize = 4;

struct PoolState {
    epoch: u64,
    settings: Arc<vw_mistral::network::NetworkSettings>,
    origin: String,
    client: reqwest::Client,
}

struct PooledSlot {
    gate: Arc<tokio::sync::Mutex<()>>,
    state: Mutex<Option<PoolState>>,
}

/// The gate travels with the response and is released only when its body ends or is dropped.
pub(super) struct SendLease {
    pub(super) route: ModelRouteLease,
    pub(super) slot_guard: Option<OwnedMutexGuard<()>>,
}

pub(crate) struct ModelSender {
    legacy: vw_mistral::ClientSlot,
    admission: Option<ModelRouteCheck>,
    owner: Option<vw_mistral::network::SystemProxyLease>,
    slots: [PooledSlot; POOLED_SLOTS],
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SendError {
    #[error("the model network route changed")]
    Route,
    #[error("the model client could not be built")]
    Build(#[from] vw_mistral::ClientError),
    #[error("the system proxy lookup failed")]
    Lookup,
    #[error("the model request could not be sent")]
    Request(#[from] reqwest::Error),
}

impl ModelSender {
    fn build_pool(
        settings: &vw_mistral::network::NetworkSettings,
        owner: Option<&vw_mistral::network::SystemProxyLease>,
    ) -> Result<reqwest::Client, vw_mistral::ClientError> {
        let builder = match owner {
            Some(owner) => owner.apply_pooled_model(settings, vw_mistral::tls_builder()),
            None => settings.apply(vw_mistral::tls_builder()),
        };
        builder
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(1)
            .pool_idle_timeout(Duration::from_secs(90))
            .build()
            .map_err(|error| vw_mistral::ClientError(error.to_string()))
    }

    pub(crate) fn new(
        legacy: vw_mistral::ClientSlot,
        admission: Option<ModelRouteCheck>,
        owner: Option<vw_mistral::network::SystemProxyLease>,
    ) -> Self {
        Self {
            legacy,
            admission,
            owner,
            slots: std::array::from_fn(|_| PooledSlot {
                gate: Arc::new(tokio::sync::Mutex::new(())),
                state: Mutex::new(None),
            }),
        }
    }

    async fn send_legacy(
        client: reqwest::Client,
        method: reqwest::Method,
        url: String,
        headers: reqwest::header::HeaderMap,
        body: reqwest::Body,
    ) -> Result<(reqwest::Response, Option<SendLease>), SendError> {
        let response = client
            .request(method, url)
            .headers(headers)
            .body(body)
            .send()
            .await?;
        Ok((response, None))
    }

    fn slot_client(
        &self,
        slot: &PooledSlot,
        origin: String,
        epoch: u64,
        settings: &Arc<vw_mistral::network::NetworkSettings>,
    ) -> Result<reqwest::Client, SendError> {
        let mut state = slot.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.as_ref().is_none_or(|state| {
            state.epoch != epoch
                || state.settings.as_ref() != settings.as_ref()
                || state.origin != origin
        }) {
            *state = Some(PoolState {
                epoch,
                settings: Arc::clone(settings),
                origin,
                client: Self::build_pool(settings, self.owner.as_ref())?,
            });
        }
        Ok(state.as_ref().ok_or(SendError::Route)?.client.clone())
    }

    pub(crate) async fn send(
        &self,
        method: reqwest::Method,
        url: String,
        headers: reqwest::header::HeaderMap,
        body: impl Into<reqwest::Body>,
    ) -> Result<(reqwest::Response, Option<SendLease>), SendError> {
        let body = body.into();
        let (legacy, settings) = self.legacy.model_client()?;
        let parsed = reqwest::Url::parse(&url).ok();
        let manual = parsed.as_ref().is_some_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && settings.configured_proxy_for_scheme(url.scheme())
        });
        // Fully configured schemes do not use the native relay in 0.1.19. Preserve that
        // admission even when the OS snapshot is unreadable.
        let owner_ready = !cfg!(any(windows, target_os = "macos"))
            || self
                .owner
                .as_ref()
                .is_some_and(vw_mistral::network::SystemProxyLease::is_active);
        let unsupported_url = parsed
            .as_ref()
            .is_none_or(|url| !matches!(url.scheme(), "http" | "https"));
        if manual || unsupported_url || self.admission.is_none() || !owner_ready {
            return Self::send_legacy(legacy, method, url, headers, body).await;
        }
        let slot = self.slots.iter().find_map(|slot| {
            slot.gate
                .clone()
                .try_lock_owned()
                .ok()
                .map(|gate| (slot, gate))
        });
        // Admission follows try_lock. It can never wait inside a pooled client for a tunnel
        // that belonged to another request when this check ran.
        let admitted =
            self.admission.as_ref().ok_or(SendError::Route)?().map_err(|_| SendError::Route)?;
        let Some(mut route) = admitted else {
            drop(slot);
            return Self::send_legacy(legacy, method, url, headers, body).await;
        };
        let direct = route.direct && !settings.has_proxy();
        let can_pool = direct && owner_ready;
        let (mut client, mut slot_gate) = if can_pool {
            if let Some((slot, gate)) = slot {
                let origin = parsed
                    .as_ref()
                    .map(|url| url.origin().ascii_serialization())
                    .ok_or(SendError::Route)?;
                (
                    self.slot_client(slot, origin, route.epoch, &settings)?,
                    Some(gate),
                )
            } else {
                // All four slots are streaming. The 0.1.19 client opens a fresh relay
                // connection, whose accept path rechecks the native route.
                (legacy.clone(), None)
            }
        } else {
            drop(slot);
            (legacy.clone(), None)
        };
        let latest = if self.owner.is_some() {
            vw_mistral::network::current()
        } else {
            self.legacy.settings()
        };
        if settings != latest {
            return Err(SendError::Route);
        }
        if can_pool
            && cfg!(any(windows, target_os = "macos"))
            && !self
                .owner
                .as_ref()
                .is_some_and(vw_mistral::network::SystemProxyLease::is_active)
        {
            // The exact owner stopped while the client was being built. Use its already
            // captured 0.1.19 client; the relay's own filter will make the final decision.
            client = legacy;
            slot_gate = None;
        }
        if route.changed.has_changed().unwrap_or(true) || !*route.changed.borrow() {
            return Err(SendError::Route);
        }
        let sending = client
            .request(method, url)
            .headers(headers)
            .body(body)
            .send();
        let response = tokio::select! {
            biased;
            _ = route.changed.changed() => return Err(SendError::Route),
            response = sending => response?,
        };
        if route.changed.has_changed().unwrap_or(true) || !*route.changed.borrow() {
            return Err(SendError::Route);
        }
        Ok((
            response,
            Some(SendLease {
                route,
                slot_guard: slot_gate,
            }),
        ))
    }
}

#[cfg(test)]
#[path = "server_model_route_tests.rs"]
mod tests;
