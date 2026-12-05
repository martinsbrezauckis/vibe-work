//! Guard routing and availability setters. Saved values are compared before notifying running requests.
//! Uses the parent guard state and upstream configuration; called by network settings and vault lifecycle.

use super::{Arc, NetGuard, PoisonError};

impl NetGuard {
    /// Sets the user's proxy for public requests (Settings > Network; the system's proxy is used until this is
    /// called). A host-owned automatic relay also uses it for checked local system routes. Takes effect for the
    /// next connection. A changed value closes older connections on this listener.
    pub fn set_upstream(&self, upstream: crate::Upstream) {
        let mut current = self
            .inner
            .upstream
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        #[cfg(feature = "proxy-transports")]
        if current.same_configuration(&upstream) {
            return;
        }
        #[cfg(feature = "proxy-transports")]
        self.inner.proxy_disabled.store(
            upstream.proxy_disabled(),
            std::sync::atomic::Ordering::Release,
        );
        *current = Arc::new(upstream);
        // Every accepted connection watches availability, including manual and Linux routes.
        self.inner.enabled.send_modify(|_| {});
        #[cfg(feature = "proxy-transports")]
        if self.inner.system_client_mode && cfg!(any(windows, target_os = "macos")) {
            // Keep readers behind the write lock until older route leases are revoked.
            self.inner.revoke_route();
        }
        drop(current);
    }

    /// Enables forwarding. A change also closes existing connections, including authenticated tunnels.
    /// Used by the vault's proxy forwarder; disabled connections never reach an upstream.
    pub fn set_enabled(&self, enabled: bool) {
        let changed = self.inner.enabled.send_if_modified(|current| {
            if *current == enabled {
                return false;
            }
            *current = enabled;
            true
        });
        #[cfg(not(feature = "proxy-transports"))]
        let _ = changed;
        #[cfg(feature = "proxy-transports")]
        if changed {
            self.inner.system_changed.send_replace(enabled);
            if self.inner.system_client_mode {
                self.inner.bump_route_epoch();
            }
        }
    }
}
