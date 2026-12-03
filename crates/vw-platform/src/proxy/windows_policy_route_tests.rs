//! Route-watch identity regressions for Windows discovery, runnable with fake policy results on every OS.
//! Depends on the parent policy and opaque configuration fingerprints; called by the platform test suite.
use super::*;

fn direct_routes() -> Vec<String> {
    vec!["direct://".into()]
}

#[test]
fn synchronous_discovery_changes_the_watched_fingerprint_without_another_admission() {
    for result in [
        Ok(vec!["http://found.test:8080".into()]),
        Err(Failure::Internal),
    ] {
        let policy = Policy::default();
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || Ok(direct_routes())
            ),
            Ok(direct_routes())
        );
        let configuration = crate::proxy::ProxyFingerprint(vec![Some(vec![1])]);
        let before = policy.watcher_fingerprint(configuration.clone());
        policy.state.lock().unwrap().absent_until = Some(Instant::now());
        let _ = policy.resolve(Mode::Discover, || result, || panic!("must not fall back"));
        assert_ne!(
            policy.watcher_fingerprint(configuration),
            before,
            "the route watcher must see synchronous discovery without another admission"
        );
    }
}

#[test]
fn proved_absence_after_a_resolved_proxy_changes_the_route_revision() {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Ok(vec!["http://found.test:8080".into()]),
            || panic!("must use proxy")
        ),
        Ok(vec!["http://found.test:8080".into()])
    );
    let before = policy.route_revision();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || Ok(direct_routes())
        ),
        Ok(direct_routes())
    );
    assert_ne!(
        policy.route_revision(),
        before,
        "proxy to direct must revoke older proxy streams"
    );
}

#[test]
fn route_watcher_fingerprint_is_passive_and_keeps_unchanged_absence_stable() {
    let policy = Policy::default();
    let configuration = crate::proxy::ProxyFingerprint(vec![Some(vec![1])]);
    let cold = policy.watcher_fingerprint(configuration.clone());
    assert!(
        policy.state.lock().unwrap().last_request.is_none(),
        "polling must not count as a request"
    );
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || Ok(direct_routes())
        ),
        Ok(direct_routes())
    );
    assert_eq!(
        policy.watcher_fingerprint(configuration.clone()),
        cold,
        "initial absence eligibility must not change route identity"
    );
    policy.state.lock().unwrap().absent_until = Some(Instant::now() + Duration::from_secs(1));
    assert!(policy.refresh(
        || Err(Failure::WinHttp(12180)),
        || panic!("unchanged absence must not revoke")
    ));
    assert_eq!(
        policy.watcher_fingerprint(configuration),
        cold,
        "unchanged absence refresh must keep the same watcher fingerprint"
    );
}

#[test]
fn configuration_change_starts_a_fresh_discovery_identity() {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || Ok(direct_routes())
        ),
        Ok(direct_routes())
    );
    let previous_revision = policy.route_revision();
    policy.invalidate();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Ok(vec!["http://new-scope.test:8080".into()]),
            || panic!("must use discovered route")
        ),
        Ok(vec!["http://new-scope.test:8080".into()])
    );
    assert_eq!(
        policy.route_revision(),
        previous_revision,
        "raw configuration invalidation already cut the old scope; first discovery in the new scope must not cut it again"
    );
}

#[test]
fn per_destination_pac_direct_keeps_other_pac_routes_and_never_proves_global_absence() {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Ok(vec!["http://proxy.test:80".into()]),
            || panic!("PAC must decide")
        ),
        Ok(vec!["http://proxy.test:80".into()])
    );
    let revision = policy.route_revision();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Ok(direct_routes()),
            || panic!("PAC must decide")
        ),
        Ok(direct_routes())
    );
    assert_eq!(
        policy.route_revision(),
        revision,
        "one URL's DIRECT withdrew other PAC routes"
    );
    assert!(!policy.pool_eligible());
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::Internal),
            || Ok(direct_routes())
        ),
        Err(FAILED)
    );
}

#[test]
fn newly_discovered_pac_direct_still_withdraws_old_global_direct_routes() {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || Ok(direct_routes())
        ),
        Ok(direct_routes())
    );
    assert!(policy.pool_eligible());
    let revision = policy.route_revision();
    policy.state.lock().unwrap().absent_until = Some(Instant::now());
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Ok(direct_routes()),
            || panic!("PAC must decide")
        ),
        Ok(direct_routes())
    );
    assert_ne!(policy.route_revision(), revision);
    assert!(!policy.pool_eligible());
}
