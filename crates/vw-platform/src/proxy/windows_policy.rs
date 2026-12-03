//! Windows automatic-proxy selection, independent of `WinHTTP` so Linux tests exercise the same policy.
//! Called by the Windows adapter with native lookup and manual/default fallback closures.
use crate::sync::LockRecover;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(super) const FAILED: &str = "Windows proxy resolution failed.";
const NEGATIVE_TTL: Duration = Duration::from_secs(5 * 60);
const REFRESH_LEAD: Duration = Duration::from_secs(30);
const RECENT_REQUEST: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Manual,
    Discover,
    PacUrl,
}

impl Mode {
    pub(super) fn from_settings(auto_detect: bool, pac_url: bool) -> Self {
        if pac_url {
            Self::PacUrl
        } else if auto_detect {
            Self::Discover
        } else {
            Self::Manual
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    WinHttp(u32),
    Timeout,
    Internal,
}

impl Failure {
    fn discovery_absent(self) -> bool {
        // WinHTTP SDK codes, kept here so the policy can be tested on non-Windows hosts:
        // AUTODETECTION_FAILED, NAME_NOT_RESOLVED, UNABLE_TO_DOWNLOAD_SCRIPT (includes HTTP 404).
        // WinINet/Chromium fall back to manual settings when automatic initialization times out:
        // https://www.chromium.org/developers/design-documents/network-stack/proxy-settings-fallback/
        // Treat both ERROR_WINHTTP_TIMEOUT (12002) and our bounded callback wait the same way.
        // Script evaluation, authentication and resolver-service errors still fail closed.
        matches!(
            self,
            Self::WinHttp(12180 | 12007 | 12167 | 12002) | Self::Timeout
        )
    }

    fn proved_absent(self) -> bool {
        // Only WinHTTP's explicit AUTODETECTION_FAILED proves no PAC was found. DNS,
        // download and timeout errors keep their 0.1.19 fallback but cannot admit a pool.
        self == Self::WinHttp(12180)
    }
}

#[derive(Default)]
pub(super) struct Policy {
    state: Mutex<Cache>,
}

#[derive(Default, PartialEq, Eq)]
enum ObservedRoute {
    #[default]
    Unconfirmed,
    Absent,
    // A PAC result, including DIRECT; no destination list is cached.
    Resolved,
}

#[derive(Default)]
struct Cache {
    absent_until: Option<Instant>,
    strict_absent: bool,
    refreshing: bool,
    failed_refresh: bool,
    last_request: Option<Instant>,
    generation: u64,
    route_revision: u64,
    observed_route: ObservedRoute,
}

impl Cache {
    fn observe_route(&mut self, result: &Result<Vec<String>, Failure>) {
        let next = match result {
            Err(error) if error.proved_absent() => ObservedRoute::Absent,
            Ok(_) => ObservedRoute::Resolved,
            Err(_) => ObservedRoute::Unconfirmed,
        };
        if self.observed_route != ObservedRoute::Unconfirmed && self.observed_route != next {
            self.route_revision = self.route_revision.wrapping_add(1);
        }
        self.observed_route = next;
    }
}

struct RefreshHold<F: FnMut(bool)>(F);
impl<F: FnMut(bool)> RefreshHold<F> {
    fn new(mut notify: F) -> Self {
        notify(true);
        Self(notify)
    }
}
impl<F: FnMut(bool)> Drop for RefreshHold<F> {
    fn drop(&mut self) {
        (self.0)(false);
    }
}

impl Policy {
    #[cfg(any(windows, test))]
    pub(super) fn route_revision(&self) -> u64 {
        self.state.lock_or_recover().route_revision
    }

    /// Polling must not extend request recency or compare temporary pool eligibility.
    pub(super) fn watcher_fingerprint(
        &self,
        configuration: super::ProxyFingerprint,
    ) -> super::ProxyFingerprint {
        configuration.with_route_revision(self.route_revision())
    }

    #[cfg(test)]
    pub(super) fn pool_eligible(&self) -> bool {
        self.observation().0
    }

    pub(super) fn observation(&self) -> (bool, u64) {
        let now = Instant::now();
        let mut cache = self.state.lock_or_recover();
        cache.last_request = Some(now);
        (
            cache.strict_absent
                && !cache.refreshing
                && !cache.failed_refresh
                && cache.absent_until.is_some_and(|until| now < until),
            cache.route_revision,
        )
    }

    #[cfg(any(windows, test))]
    pub(super) fn invalidate(&self) {
        let mut cache = self.state.lock_or_recover();
        cache.generation = cache.generation.wrapping_add(1);
        cache.absent_until = None;
        cache.strict_absent = false;
        cache.failed_refresh = false;
        cache.refreshing = false;
        cache.observed_route = ObservedRoute::Unconfirmed;
    }

    /// A bounded native worker calls this shortly before a cached absence expires.
    /// It never holds the policy lock during `WinHTTP`. New admission is closed while
    /// probing; existing direct streams are held until publication, and revoked on a changed or uncertain route.
    #[cfg(test)]
    pub(super) fn refresh(
        &self,
        automatic: impl FnOnce() -> Result<Vec<String>, Failure>,
        revoke: impl FnMut(),
    ) -> bool {
        self.refresh_with_hold(automatic, |_| {}, revoke)
    }

    pub(super) fn refresh_with_hold(
        &self,
        automatic: impl FnOnce() -> Result<Vec<String>, Failure>,
        hold: impl FnMut(bool),
        mut revoke: impl FnMut(),
    ) -> bool {
        let now = Instant::now();
        let generation = {
            let mut cache = self.state.lock_or_recover();
            if cache.refreshing
                || cache
                    .absent_until
                    .is_none_or(|until| until > now + REFRESH_LEAD)
                || cache
                    .last_request
                    .is_none_or(|last| now.duration_since(last) > RECENT_REQUEST)
            {
                return false;
            }
            cache.refreshing = true;
            cache.generation
        };
        let _hold = RefreshHold::new(hold);
        let started = Instant::now();
        let result = automatic();
        // Refreshing a still-absent WPAD entry does not change any active route. Keep
        // admission closed, and revoke only a changed or unconfirmed result before it
        // is published. Stay outside the cache lock (guard -> policy lock order).
        if !matches!(result, Err(error) if error.proved_absent()) {
            revoke();
        }
        let mut cache = self.state.lock_or_recover();
        if cache.generation != generation {
            return false;
        }
        cache.refreshing = false;
        cache.observe_route(&result);
        match result {
            Err(error) if error.proved_absent() => {
                cache.absent_until = Some(started + NEGATIVE_TTL);
                cache.strict_absent = true;
                cache.failed_refresh = false;
            }
            Err(_) => {
                cache.absent_until = None;
                cache.strict_absent = false;
                cache.failed_refresh = true;
            }
            Ok(_) => {
                cache.absent_until = None;
                cache.strict_absent = false;
                cache.failed_refresh = false;
            }
        }
        true
    }

    pub(super) fn resolve(
        &self,
        mode: Mode,
        automatic: impl FnOnce() -> Result<Vec<String>, Failure>,
        fallback: impl FnOnce() -> Result<Vec<String>, &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        // Only cache absence, never per-URL PAC routes or manual settings. Each call reads fresh
        // IE/default settings; an explicit PAC always runs, even while a negative entry is live.
        let started = Instant::now();
        let mut cache = self.state.lock_or_recover();
        cache.last_request = Some(started);
        if mode != Mode::Discover {
            cache.generation = cache.generation.wrapping_add(1);
            cache.absent_until = None;
            cache.strict_absent = false;
            cache.failed_refresh = false;
            cache.refreshing = false;
            cache.observed_route = ObservedRoute::Unconfirmed;
            drop(cache);
            return if mode == Mode::Manual {
                fallback()
            } else {
                automatic().map_err(|_| FAILED)
            };
        }
        if cache.failed_refresh {
            // The first connection after a failed background probe refuses the route. Later
            // connections may run a fresh bounded WinHTTP probe, as they did before refresh.
            cache.failed_refresh = false;
            return Err(FAILED);
        }
        if cache.refreshing {
            // A cached absence may still be within its five-minute lifetime, but the
            // refresh can already have found a proxy. Do not admit a new DIRECT tunnel.
            return Err(FAILED);
        }
        if cache.absent_until.is_some_and(|until| started < until) {
            drop(cache);
            return fallback();
        }
        // Do not serialize per-URL PAC evaluation behind this cache: the guard has a 15s deadline
        // shared by queueing and lookup. Concurrent cold misses may each wait once (the guard bounds
        // workers to four); subsequent connections skip WinHTTP for the entire negative TTL.
        cache.absent_until = None;
        cache.strict_absent = false;
        let generation = cache.generation;
        drop(cache);
        let result = automatic();
        let mut cache = self.state.lock_or_recover();
        if cache.generation != generation {
            return Err(FAILED);
        }
        cache.observe_route(&result);
        match result {
            Err(error) if error.discovery_absent() => {
                cache.absent_until = Some(started + NEGATIVE_TTL);
                cache.strict_absent = error.proved_absent();
                cache.failed_refresh = false;
                drop(cache);
                fallback()
            }
            result => result.map_err(|_| FAILED),
        }
    }
}

#[cfg(test)]
#[path = "windows_policy_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "windows_policy_route_tests.rs"]
mod route_tests;

#[cfg(test)]
#[path = "windows_policy_hold_tests.rs"]
mod hold_tests;
