//! OS-owned proxy/PAC resolution for the optional guard. Depends on `WinHTTP`, `CFNetwork` or libproxy.
//! Called on bounded worker threads after destination policy approval. Returns URL lists in OS order;
//! errors never include settings or credentials. No JavaScript evaluator or WPAD discovery is implemented here.
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_log;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", test))]
mod macos_policy;
#[cfg(any(windows, target_os = "macos", test))]
mod manual;
#[cfg(any(windows, target_os = "macos", test))]
mod state;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
mod windows_policy;

/// An exact, opaque native proxy-route snapshot. Windows also tracks its local discovery revision.
/// It may contain proxy addresses or sign-ins, so its contents are never printed.
/// Equality only compares snapshots from this OS.
#[derive(Clone, PartialEq, Eq)]
pub struct ProxyFingerprint(Vec<Option<Vec<u8>>>);

impl ProxyFingerprint {
    #[cfg(any(windows, test))]
    fn with_route_revision(mut self, revision: u64) -> Self {
        self.0.push(Some(revision.to_le_bytes().to_vec()));
        self
    }
}

impl std::fmt::Debug for ProxyFingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProxyFingerprint")
    }
}

#[cfg(target_os = "linux")]
fn linux_fingerprint_with(
    resolve: impl Fn(&str) -> Result<Vec<String>, &'static str>,
    environment: impl Fn(&str) -> Option<Vec<u8>>,
) -> ProxyFingerprint {
    let mut fields: Vec<Option<Vec<u8>>> = [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
    ]
    .into_iter()
    .map(environment)
    .collect();
    for url in [
        "http://vibe-work-route.invalid/",
        "https://vibe-work-route.invalid/",
    ] {
        match resolve(url) {
            Ok(routes) if !routes.is_empty() && routes.len() <= 32 => {
                fields.push(Some(vec![0]));
                fields.push(Some(routes.len().to_le_bytes().to_vec()));
                fields.extend(routes.into_iter().map(|route| Some(route.into_bytes())));
            }
            _ => fields.push(Some(vec![1])),
        }
    }
    ProxyFingerprint(fields)
}

/// One local native proxy snapshot and its conservative global-direct decision.
/// The snapshot is opaque because it can contain proxy addresses and sign-ins.
/// Equality tracks the route configuration, not transient pooling eligibility.
#[derive(Clone, Eq)]
pub struct ProxyObservation {
    fingerprint: ProxyFingerprint,
    global_direct: bool,
    route_revision: u64,
}

impl PartialEq for ProxyObservation {
    fn eq(&self, other: &Self) -> bool {
        self.fingerprint == other.fingerprint && self.route_revision == other.route_revision
    }
}

impl ProxyObservation {
    /// The same route identity read by the periodic watcher on this platform.
    #[must_use]
    pub fn watcher_fingerprint(&self) -> ProxyFingerprint {
        #[cfg(windows)]
        return self
            .fingerprint
            .clone()
            .with_route_revision(self.route_revision);
        #[cfg(not(windows))]
        self.fingerprint.clone()
    }

    /// True only when the OS has no configured proxy or PAC and discovery is off,
    /// or Windows has a fresh explicit no-PAC discovery result.
    #[must_use]
    pub fn global_direct(&self) -> bool {
        self.global_direct
    }
}

impl std::fmt::Debug for ProxyObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProxyObservation")
    }
}

/// Read the same native configuration used for the relay fingerprint and classify
/// whether it is globally direct. No PAC or network lookup is performed.
///
/// # Errors
/// An unreadable or malformed local configuration; callers must fail closed.
pub fn observe() -> Result<ProxyObservation, &'static str> {
    #[cfg(target_os = "linux")]
    return Ok(ProxyObservation {
        fingerprint: fingerprint()?,
        global_direct: false,
        route_revision: 0,
    });
    #[cfg(windows)]
    return windows::observe();
    #[cfg(target_os = "macos")]
    return macos::observe();
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    Err("System proxy discovery is unavailable.")
}

/// Refresh a recent Windows negative discovery result on a background worker.
/// Calls hold(true) before lookup and hold(false) after publication or an abandoned probe.
/// Revokes older relay streams while held if the probe cannot confirm absence. Returns true
/// when a probe ran and the relay must observe its result.
#[cfg(windows)]
pub fn refresh_discovery_if_due(hold: impl FnMut(bool), revoke: impl FnMut()) -> bool {
    windows::refresh_discovery_if_due(hold, revoke)
}

/// Read the current native proxy configuration without resolving a destination or downloading PAC.
/// A changed value means clients must close old routes before using the next request.
///
/// # Errors
/// A fixed, credential-free reason when the configuration cannot be read safely. The caller must
/// keep existing automatic routes closed until a later read succeeds.
pub fn fingerprint() -> Result<ProxyFingerprint, &'static str> {
    #[cfg(target_os = "linux")]
    return Ok(linux_fingerprint_with(linux::resolve, |key| {
        use std::os::unix::ffi::OsStrExt as _;
        std::env::var_os(key).map(|value| value.as_os_str().as_bytes().to_vec())
    }));
    #[cfg(windows)]
    return windows::fingerprint();
    #[cfg(target_os = "macos")]
    return macos::fingerprint();
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    Err("System proxy discovery is unavailable.")
}

/// Query native proxy settings for an allowed URL. `direct://` is an explicit direct result.
///
/// # Errors
/// A fixed error if native lookup fails; callers must not infer DIRECT from a failure.
pub fn resolve(url: &str) -> Result<Vec<String>, &'static str> {
    #[cfg(target_os = "linux")]
    return linux::resolve(url);
    #[cfg(windows)]
    return windows::resolve(url);
    #[cfg(target_os = "macos")]
    return macos::resolve(url);
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = url;
        Err("System proxy discovery is unavailable.")
    }
}

#[cfg(test)]
mod fingerprint_tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_probe_snapshot_tracks_route_and_environment_changes() {
        use std::cell::Cell;

        let route = Cell::new("direct://");
        let inherited = Cell::new("none");
        let snapshot = || {
            super::linux_fingerprint_with(
                |_| Ok(vec![route.get().to_owned()]),
                |_| Some(inherited.get().as_bytes().to_vec()),
            )
        };
        let first = snapshot();
        route.set("http://proxy.invalid:8080");
        let second = snapshot();
        assert_ne!(first, second);
        inherited.set("changed");
        let third = snapshot();
        assert_ne!(second, third);
    }

    #[test]
    fn snapshot_is_stable_and_debug_hides_proxy_values() {
        let first = fingerprint().expect("the system proxy snapshot");
        for _ in 0..32 {
            let next = fingerprint().expect("the unchanged system proxy snapshot");
            assert_eq!(first, next);
        }
        let secret = ProxyFingerprint(vec![Some(b"user:password@proxy.invalid".to_vec())]);
        assert_eq!(format!("{secret:?}"), "ProxyFingerprint");
        assert_ne!(first, secret);
    }

    #[test]
    fn pooling_eligibility_change_preserves_the_same_native_route() {
        let first = ProxyObservation {
            fingerprint: ProxyFingerprint(vec![Some(vec![1])]),
            global_direct: false,
            route_revision: 0,
        };
        let eligible = ProxyObservation {
            global_direct: true,
            ..first.clone()
        };
        assert_eq!(
            first, eligible,
            "WPAD cache eligibility is not an OS route change"
        );
        assert!(!first.global_direct());
        assert!(eligible.global_direct());
        let discovered = ProxyObservation {
            route_revision: 1,
            ..eligible.clone()
        };
        assert_ne!(eligible, discovered, "a discovered route must still revoke");
        let changed = ProxyObservation {
            fingerprint: ProxyFingerprint(vec![Some(vec![2])]),
            ..eligible.clone()
        };
        assert_ne!(
            eligible, changed,
            "a real configuration change must still revoke"
        );
    }
    #[test]
    fn field_boundaries_and_missing_values_change_the_snapshot() {
        let joined = ProxyFingerprint(vec![Some(b"ab".to_vec()), Some(b"c".to_vec())]);
        let separated = ProxyFingerprint(vec![Some(b"a".to_vec()), Some(b"bc".to_vec())]);
        let missing = ProxyFingerprint(vec![None, Some(b"c".to_vec())]);
        let empty = ProxyFingerprint(vec![Some(Vec::new()), Some(b"c".to_vec())]);
        assert_ne!(joined, separated);
        assert_ne!(missing, empty);
    }
}
