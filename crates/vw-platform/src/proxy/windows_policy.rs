//! Windows automatic-proxy selection, independent of `WinHTTP` so Linux tests exercise the same policy.
//! Called by the Windows adapter with native lookup and manual/default fallback closures.
use super::ProxyFingerprint;
use crate::sync::LockRecover;
use std::collections::{HashMap, VecDeque};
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
    // An ambiguous discovery error allowed a direct fallback under the cold-cache policy.
    FallbackDirect,
    Absent,
    // A PAC result, including DIRECT; no destination list is cached.
    Resolved,
}

#[derive(Default)]
struct Cache {
    absent_until: Option<Instant>,
    refresh_retry_at: Option<Instant>,
    strict_absent: bool,
    refreshing: bool,
    failed_refresh: bool,
    last_request: Option<Instant>,
    generation: u64,
    successful_lookups: u64,
    next_lookup: u64,
    lookups: HashMap<String, LookupOrder>,
    route_revision: u64,
    observed_route: ObservedRoute,
    configuration: Option<ProxyFingerprint>,
    answers: RecentAnswers,
}

const ANSWER_TTL: Duration = Duration::from_secs(120);
const MAX_RECENT_ANSWERS: usize = 64;
const MAX_ANSWER_BYTES: usize = 64 * 1024;

#[derive(Default, PartialEq, Eq)]
enum ProxyKnowledge {
    #[default]
    Unknown,
    PreviousConfiguration,
    CurrentConfiguration,
}

#[derive(Default)]
struct RecentAnswers {
    proxy: ProxyKnowledge,
    by_url: VecDeque<RecentAnswer>,
}

struct RecentAnswer {
    url: String,
    routes: Vec<String>,
    observed: Instant,
}

impl RecentAnswers {
    fn record(&mut self, url: &str, routes: &[String], started: Instant) -> bool {
        self.observe_proxy(routes);
        let previous = self.by_url.iter().position(|answer| answer.url == url);
        let changed = previous
            .and_then(|index| self.by_url.remove(index))
            .is_some_and(|answer| answer.routes != routes);

        if url
            .len()
            .saturating_add(routes.iter().map(String::len).sum())
            <= MAX_ANSWER_BYTES
        {
            if self.by_url.len() == MAX_RECENT_ANSWERS {
                self.by_url.pop_front();
            }
            self.by_url.push_back(RecentAnswer {
                url: url.to_owned(),
                routes: routes.to_vec(),
                observed: started,
            });
        }
        changed
    }

    fn change_configuration(&mut self) {
        self.by_url.clear();
        if self.proxy == ProxyKnowledge::CurrentConfiguration {
            self.proxy = ProxyKnowledge::PreviousConfiguration;
        }
    }

    fn observe_proxy(&mut self, routes: &[String]) {
        if routes.iter().any(|route| route != "direct://") {
            self.proxy = ProxyKnowledge::CurrentConfiguration;
        }
    }

    fn allows_fallback(&self, failure: Failure) -> bool {
        match self.proxy {
            ProxyKnowledge::Unknown => true,
            ProxyKnowledge::PreviousConfiguration => failure.proved_absent(),
            ProxyKnowledge::CurrentConfiguration => false,
        }
    }

    fn reuse(&self, url: &str, now: Instant) -> Option<Vec<String>> {
        let answer = self.by_url.iter().find(|answer| answer.url == url)?;
        (now.saturating_duration_since(answer.observed) < ANSWER_TTL
            && !answer.routes.is_empty()
            && answer.routes.iter().all(|route| route != "direct://"))
        .then(|| answer.routes.clone())
    }
}

#[derive(Default)]
struct LookupOrder {
    pending: usize,
    newest: Option<(u64, Vec<String>)>,
}

enum Completion {
    Current,
    Duplicate,
    Superseded,
}

struct Lookup<'a> {
    policy: &'a Policy,
    url: Option<&'a str>,
    sequence: u64,
}

impl Lookup<'_> {
    fn complete(mut self, cache: &mut Cache, routes: Option<&[String]>) -> Completion {
        self.url.take().map_or(Completion::Current, |url| {
            cache.complete(url, self.sequence, routes)
        })
    }
}

impl Drop for Lookup<'_> {
    fn drop(&mut self) {
        if let Some(url) = self.url {
            self.policy
                .state
                .lock_or_recover()
                .complete(url, self.sequence, None);
        }
    }
}

impl Cache {
    fn observe_route(&mut self, result: &Result<Vec<String>, Failure>) {
        let next = match result {
            Err(error) if error.proved_absent() => ObservedRoute::Absent,
            Ok(_) => ObservedRoute::Resolved,
            Err(_) if self.observed_route == ObservedRoute::FallbackDirect => {
                ObservedRoute::FallbackDirect
            }
            Err(_) => ObservedRoute::Unconfirmed,
        };
        let observed_change = self.observed_route != next
            && self.observed_route != ObservedRoute::Unconfirmed
            && !matches!(
                (&self.observed_route, &next),
                (ObservedRoute::FallbackDirect, ObservedRoute::Absent)
            );
        if observed_change {
            self.route_revision = self.route_revision.wrapping_add(1);
        }
        self.observed_route = next;
    }

    fn invalidate_configuration(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.clear_absence();
        self.failed_refresh = false;
        self.refreshing = false;
        self.observed_route = ObservedRoute::Unconfirmed;
        self.answers.change_configuration();
    }

    fn record_answer(&mut self, url: Option<&str>, routes: &[String], started: Instant) {
        if let Some(url) = url
            && self.configuration.is_some()
            && self.answers.record(url, routes, started)
        {
            self.route_revision = self.route_revision.wrapping_add(1);
        }
    }

    fn preserve_on_unanswered_discovery(&self, result: &Result<Vec<String>, Failure>) -> bool {
        self.configuration.is_some()
            && matches!(result, Err(error) if error.discovery_absent() && !error.proved_absent())
    }

    fn clear_absence(&mut self) {
        self.absent_until = None;
        self.refresh_retry_at = None;
        self.strict_absent = false;
    }

    fn discovered(&mut self) {
        self.successful_lookups = self.successful_lookups.wrapping_add(1);
        self.clear_absence();
        self.failed_refresh = false;
    }

    fn begin<'a>(&mut self, policy: &'a Policy, url: Option<&'a str>) -> Lookup<'a> {
        if let Some(url) = url {
            self.next_lookup = self.next_lookup.wrapping_add(1);
            self.lookups.entry(url.to_owned()).or_default().pending += 1;
        }
        Lookup {
            policy,
            url,
            sequence: self.next_lookup,
        }
    }

    fn complete(&mut self, url: &str, sequence: u64, routes: Option<&[String]>) -> Completion {
        let Some(order) = self.lookups.get_mut(url) else {
            return Completion::Superseded;
        };
        let completion = match order.newest.as_ref() {
            Some((latest, latest_routes)) if *latest > sequence => {
                if Some(latest_routes.as_slice()) == routes {
                    Completion::Duplicate
                } else {
                    Completion::Superseded
                }
            }
            _ => {
                if order.pending > 1
                    && let Some(routes) = routes
                {
                    order.newest = Some((sequence, routes.to_vec()));
                }
                Completion::Current
            }
        };
        order.pending -= 1;
        if order.pending == 0 {
            self.lookups.remove(url);
        }
        completion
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
        self.observation(None).0
    }

    pub(super) fn observation(&self, configuration: Option<u64>) -> (bool, u64) {
        let now = Instant::now();
        let mut cache = self.state.lock_or_recover();
        let current = configuration.map_or_else(
            || cache.configuration.is_none(),
            |generation| cache.generation == generation,
        );
        if current {
            cache.last_request = Some(now);
        }
        (
            current
                && cache.strict_absent
                && !cache.refreshing
                && !cache.failed_refresh
                && cache.absent_until.is_some_and(|until| now < until),
            cache.route_revision,
        )
    }

    #[cfg(test)]
    pub(super) fn invalidate(&self) {
        self.state.lock_or_recover().invalidate_configuration();
    }

    pub(super) fn confirm_configuration(&self, configuration: &ProxyFingerprint) -> u64 {
        let mut cache = self.state.lock_or_recover();
        if cache.configuration.as_ref() != Some(configuration) {
            if cache.configuration.is_some() {
                cache.route_revision = cache.route_revision.wrapping_add(1);
            }
            cache.invalidate_configuration();
            cache.configuration = Some(configuration.clone());
        }
        cache.generation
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
            let due = cache
                .absent_until
                .is_some_and(|until| until <= now + REFRESH_LEAD)
                || cache.refresh_retry_at.is_some_and(|retry| retry <= now);
            if cache.refreshing
                || !due
                || cache
                    .last_request
                    .is_none_or(|last| now.saturating_duration_since(last) > RECENT_REQUEST)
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
        let preserve_route = {
            let cache = self.state.lock_or_recover();
            if cache.generation != generation {
                return false;
            }
            cache.preserve_on_unanswered_discovery(&result)
        };
        if !preserve_route && !matches!(result, Err(error) if error.proved_absent()) {
            revoke();
        }
        let mut cache = self.state.lock_or_recover();
        if cache.generation != generation {
            return false;
        }
        cache.refreshing = false;
        if !preserve_route {
            cache.observe_route(&result);
        }
        match result {
            Err(error) if error.proved_absent() => {
                cache.absent_until = Some(started + NEGATIVE_TTL);
                cache.refresh_retry_at = None;
                cache.strict_absent = true;
                cache.failed_refresh = false;
            }
            Err(_) => {
                cache.clear_absence();
                cache.failed_refresh = true;
                if preserve_route {
                    // Retry in the background without admitting clients on an expired absence.
                    cache.refresh_retry_at = Some(Instant::now() + REFRESH_LEAD);
                } else if cache.observed_route == ObservedRoute::FallbackDirect {
                    cache.observed_route = ObservedRoute::Unconfirmed;
                }
            }
            Ok(routes) => {
                if cache.configuration.is_some() {
                    cache.answers.observe_proxy(&routes);
                }
                cache.discovered();
            }
        }
        true
    }

    #[cfg(test)]
    pub(super) fn resolve(
        &self,
        mode: Mode,
        automatic: impl FnOnce() -> Result<Vec<String>, Failure>,
        fallback: impl FnOnce() -> Result<Vec<String>, &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        self.resolve_target(None, mode, automatic, fallback)
    }

    #[cfg(test)]
    fn resolve_target(
        &self,
        url: Option<&str>,
        mode: Mode,
        automatic: impl FnOnce() -> Result<Vec<String>, Failure>,
        fallback: impl FnOnce() -> Result<Vec<String>, &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        self.resolve_inner(url, None, mode, automatic, fallback)
    }

    pub(super) fn resolve_scoped(
        &self,
        url: &str,
        configuration: u64,
        mode: Mode,
        automatic: impl FnOnce() -> Result<Vec<String>, Failure>,
        fallback: impl FnOnce() -> Result<Vec<String>, &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        self.resolve_inner(Some(url), Some(configuration), mode, automatic, fallback)
    }

    fn resolve_inner(
        &self,
        url: Option<&str>,
        configuration: Option<u64>,
        mode: Mode,
        automatic: impl FnOnce() -> Result<Vec<String>, Failure>,
        fallback: impl FnOnce() -> Result<Vec<String>, &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        // Only cache absence. The per-URL lookups below compare overlapping answers
        // and discard their routes after the last lookup completes.
        let started = Instant::now();
        let mut cache = self.state.lock_or_recover();
        if configuration.is_some_and(|generation| generation != cache.generation) {
            return Err(FAILED);
        }
        cache.last_request = Some(started);
        if mode != Mode::Discover {
            if configuration.is_none() {
                // The portable, unscoped policy tests supply settings directly.
                cache.generation = cache.generation.wrapping_add(1);
                cache.clear_absence();
                cache.failed_refresh = false;
                cache.refreshing = false;
            }
            if mode == Mode::Manual {
                drop(cache);
                let result = fallback()?;
                if configuration
                    .is_some_and(|generation| self.state.lock_or_recover().generation != generation)
                {
                    return Err(FAILED);
                }
                return Ok(result);
            }
            let lookup = cache.begin(self, url);
            drop(cache);
            let result = automatic();
            let mut cache = self.state.lock_or_recover();
            let current = configuration.is_none_or(|generation| generation == cache.generation);
            let completion =
                lookup.complete(&mut cache, result.as_deref().ok().filter(|_| current));
            if !current || matches!(completion, Completion::Superseded) {
                return Err(FAILED);
            }
            if matches!(completion, Completion::Current)
                && let Ok(routes) = &result
            {
                cache.record_answer(url, routes, started);
            }
            return result.map_err(|_| FAILED);
        }
        if cache.failed_refresh {
            // The first connection after a failed background probe refuses the route. Later
            // connections may run a fresh bounded WinHTTP probe, as they did before refresh.
            cache.failed_refresh = false;
            return Err(FAILED);
        }
        if cache.refreshing {
            return Err(FAILED);
        }
        let epoch = (cache.generation, cache.successful_lookups);
        if cache.absent_until.is_some_and(|until| started < until) {
            drop(cache);
            return self.resolve_fallback(epoch, fallback);
        }
        cache.absent_until = None;
        cache.strict_absent = false;
        let lookup = cache.begin(self, url);
        drop(cache);
        let result = automatic();
        let mut cache = self.state.lock_or_recover();
        let current = cache.generation == epoch.0
            && !cache.refreshing
            && (result.is_ok() || cache.successful_lookups == epoch.1);
        let completion = lookup.complete(&mut cache, result.as_deref().ok().filter(|_| current));
        if !current || matches!(completion, Completion::Superseded) {
            return Err(FAILED);
        }
        if matches!(completion, Completion::Duplicate) {
            return if cache.observed_route == ObservedRoute::Resolved {
                result.map_err(|_| FAILED)
            } else {
                Err(FAILED)
            };
        }
        if matches!(result, Err(error) if error.discovery_absent() && !cache.answers.allows_fallback(error))
        {
            return url
                .and_then(|url| cache.answers.reuse(url, Instant::now()))
                .ok_or(FAILED);
        }
        if !cache.preserve_on_unanswered_discovery(&result) {
            cache.observe_route(&result);
        }
        match result {
            Ok(routes) => {
                cache.discovered();
                cache.record_answer(url, &routes, started);
                Ok(routes)
            }
            Err(error) if error.discovery_absent() => {
                cache.absent_until = Some(started + NEGATIVE_TTL);
                cache.strict_absent = error.proved_absent();
                if error.proved_absent() {
                    cache.answers.proxy = ProxyKnowledge::Unknown;
                }
                cache.failed_refresh = false;
                drop(cache);
                self.resolve_fallback(epoch, fallback)
            }
            Err(_) => Err(FAILED),
        }
    }

    fn resolve_fallback(
        &self,
        epoch: (u64, u64),
        fallback: impl FnOnce() -> Result<Vec<String>, &'static str>,
    ) -> Result<Vec<String>, &'static str> {
        let routes = fallback()?;
        let mut cache = self.state.lock_or_recover();
        if (cache.generation, cache.successful_lookups) != epoch || cache.refreshing {
            return Err(FAILED);
        }
        if cache.observed_route == ObservedRoute::Unconfirmed
            && routes.iter().any(|route| route == "direct://")
        {
            cache.observed_route = ObservedRoute::FallbackDirect;
        }
        Ok(routes)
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

#[cfg(test)]
#[path = "windows_policy_scope_tests.rs"]
mod scope_tests;
