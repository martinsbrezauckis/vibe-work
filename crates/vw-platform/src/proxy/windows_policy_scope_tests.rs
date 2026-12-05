//! Exact-route, freshness and scope controls for Windows automatic proxy reuse.
//! Fake native replies exercise the same publication path as the Windows adapter.
use super::*;

const TARGET: &str = "https://target.invalid/path?item=1";
const OTHER: &str = "https://target.invalid/path?item=2";

fn routes(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn configure(policy: &Policy, identity: u8) -> u64 {
    policy.confirm_configuration(&ProxyFingerprint(vec![Some(vec![identity])]))
}

fn automatic(
    policy: &Policy,
    scope: u64,
    url: &str,
    answer: Result<Vec<String>, Failure>,
) -> Result<Vec<String>, &'static str> {
    policy.resolve_scoped(
        url,
        scope,
        Mode::Discover,
        || answer,
        || panic!("this lookup must not reach fallback"),
    )
}

#[test]
fn uncertain_refreshes_keep_two_admitted_streams_and_refuse_the_next_lookup() {
    for failure in [
        Failure::WinHttp(12007),
        Failure::WinHttp(12167),
        Failure::Timeout,
    ] {
        let policy = Policy::default();
        let scope = configure(&policy, 1);
        let revision = policy.route_revision();
        let (withdraw, first_chat) = tokio::sync::watch::channel(false);
        let second_chat = withdraw.subscribe();
        assert_eq!(
            policy.resolve_scoped(
                TARGET,
                scope,
                Mode::Discover,
                || Err(failure),
                || { Ok(routes(&["direct://"])) }
            ),
            Ok(routes(&["direct://"]))
        );
        policy.state.lock().unwrap().absent_until = Some(Instant::now());
        for attempt in 0..2 {
            assert!(policy.refresh(
                || Err(failure),
                || {
                    withdraw.send_replace(true);
                }
            ));
            assert!(!first_chat.has_changed().unwrap(), "{failure:?}");
            assert!(!second_chat.has_changed().unwrap(), "{failure:?}");
            assert_eq!(policy.route_revision(), revision);
            assert!(!policy.observation(Some(scope)).0);
            assert_eq!(
                policy.resolve_scoped(
                    TARGET,
                    scope,
                    Mode::Discover,
                    || {
                        panic!("first request after the failed refresh must refuse");
                    },
                    || panic!("failed refresh must not fallback")
                ),
                Err(FAILED)
            );
            let mut cache = policy.state.lock().unwrap();
            assert!(
                cache.absent_until.is_none(),
                "must not cache a usable absence"
            );
            let scheduled = cache.refresh_retry_at.unwrap();
            assert!(scheduled > Instant::now());
            if attempt == 0 {
                cache.refresh_retry_at = Some(Instant::now());
            }
        }
        policy.state.lock().unwrap().refresh_retry_at = Some(Instant::now());
        assert!(policy.refresh(
            || Ok(routes(&["http://found.invalid:8080"])),
            || {
                withdraw.send_replace(true);
            }
        ));
        assert!(first_chat.has_changed().unwrap());
        assert!(second_chat.has_changed().unwrap());
        assert_ne!(policy.route_revision(), revision);
        assert_eq!(
            automatic(&policy, scope, OTHER, Err(Failure::Timeout)),
            Err(FAILED)
        );
    }
}

#[test]
fn a_known_proxy_reuses_only_the_exact_recent_proxy_list() {
    let policy = Policy::default();
    let scope = configure(&policy, 1);
    let list = routes(&["http://first.invalid:8080", "http://second.invalid:8080"]);
    assert_eq!(
        automatic(&policy, scope, TARGET, Ok(list.clone())),
        Ok(list.clone())
    );
    let revision = policy.route_revision();

    for failure in [
        Failure::WinHttp(12180),
        Failure::WinHttp(12007),
        Failure::WinHttp(12167),
        Failure::WinHttp(12002),
        Failure::Timeout,
    ] {
        assert_eq!(
            automatic(&policy, scope, TARGET, Err(failure)),
            Ok(list.clone()),
            "{failure:?}"
        );
        assert_eq!(automatic(&policy, scope, OTHER, Err(failure)), Err(FAILED));
        assert_eq!(policy.route_revision(), revision);
        assert!(!policy.observation(Some(scope)).0);
    }
    assert_eq!(
        automatic(&policy, scope, TARGET, Err(Failure::Internal)),
        Err(FAILED)
    );
}

#[test]
fn an_expired_or_evicted_proxy_route_cannot_restore_direct_fallback() {
    let policy = Policy::default();
    let scope = configure(&policy, 1);
    let list = routes(&["http://learned.invalid:8080"]);
    assert_eq!(
        automatic(&policy, scope, TARGET, Ok(list.clone())),
        Ok(list.clone())
    );
    policy.state.lock().unwrap().answers.record(
        TARGET,
        &list,
        Instant::now()
            .checked_sub(Duration::from_secs(120))
            .unwrap(),
    );
    assert_eq!(
        automatic(&policy, scope, TARGET, Err(Failure::Timeout)),
        Err(FAILED)
    );

    for index in 0..64 {
        let url = format!("https://target.invalid/path?fresh={index}");
        assert_eq!(
            automatic(&policy, scope, &url, Ok(list.clone())),
            Ok(list.clone())
        );
    }
    assert_eq!(
        automatic(&policy, scope, TARGET, Err(Failure::Timeout)),
        Err(FAILED)
    );
    assert_eq!(
        automatic(
            &policy,
            scope,
            "https://target.invalid/path?fresh=63",
            Err(Failure::Timeout)
        ),
        Ok(list)
    );
}

#[test]
fn new_configuration_rejects_stale_publication_and_discards_reuse() {
    let policy = Policy::default();
    let first = configure(&policy, 1);
    let old = routes(&["http://old.invalid:8080"]);
    let new = routes(&["http://new.invalid:8080"]);
    assert_eq!(
        automatic(&policy, first, TARGET, Ok(old.clone())),
        Ok(old.clone())
    );

    let superseded = policy.resolve_scoped(
        TARGET,
        first,
        Mode::Discover,
        || {
            let second = configure(&policy, 2);
            assert_eq!(
                automatic(&policy, second, TARGET, Ok(new.clone())),
                Ok(new.clone())
            );
            Ok(old)
        },
        || panic!("a replaced configuration must not fall back"),
    );
    assert_eq!(superseded, Err(FAILED));
    assert_eq!(
        automatic(&policy, first, TARGET, Err(Failure::Timeout)),
        Err(FAILED)
    );

    let second = configure(&policy, 2);
    assert_eq!(
        automatic(&policy, second, TARGET, Err(Failure::Timeout)),
        Ok(new.clone())
    );

    let third = configure(&policy, 3);
    assert_eq!(
        policy.resolve_scoped(
            TARGET,
            third,
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || Ok(new.clone())
        ),
        Ok(new)
    );
}

#[test]
fn a_configuration_change_alone_cannot_turn_uncertain_discovery_into_direct() {
    let policy = Policy::default();
    let first = configure(&policy, 1);
    let list = routes(&["http://learned.invalid:8080"]);
    assert_eq!(
        automatic(&policy, first, TARGET, Ok(list.clone())),
        Ok(list)
    );

    let next = configure(&policy, 2);
    let direct = || Ok(routes(&["direct://"]));
    assert_eq!(
        policy.resolve_scoped(
            TARGET,
            next,
            Mode::Discover,
            || Err(Failure::Timeout),
            direct
        ),
        Err(FAILED)
    );
    assert!(!policy.observation(Some(next)).0);
    assert_eq!(
        policy.resolve_scoped(
            TARGET,
            next,
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            direct
        ),
        direct()
    );
    assert!(policy.observation(Some(next)).0);
}

#[test]
fn a_fresh_direct_answer_is_valid_but_a_mixed_or_direct_answer_is_never_reused() {
    let policy = Policy::default();
    let scope = configure(&policy, 1);
    let mixed = routes(&["direct://", "http://proxy.invalid:8080"]);
    assert_eq!(
        automatic(&policy, scope, TARGET, Ok(mixed.clone())),
        Ok(mixed)
    );
    assert_eq!(
        automatic(&policy, scope, TARGET, Err(Failure::Timeout)),
        Err(FAILED)
    );

    let revision = policy.route_revision();
    let direct = routes(&["direct://"]);
    assert_eq!(
        automatic(&policy, scope, TARGET, Ok(direct.clone())),
        Ok(direct)
    );
    assert_ne!(policy.route_revision(), revision);
    assert_eq!(
        automatic(&policy, scope, TARGET, Err(Failure::Timeout)),
        Err(FAILED)
    );
}

#[test]
fn ordered_answer_change_signals_a_revision_and_an_identical_answer_is_stable() {
    for mode in [Mode::Discover, Mode::PacUrl] {
        let policy = Policy::default();
        let scope = configure(&policy, 1);
        let first = routes(&["direct://", "http://proxy.invalid:8080"]);
        let next = routes(&["http://proxy.invalid:8080", "direct://"]);
        let resolve = |answer: Vec<String>| {
            policy.resolve_scoped(
                TARGET,
                scope,
                mode,
                || Ok(answer),
                || panic!("PAC answered"),
            )
        };
        assert_eq!(resolve(first.clone()), Ok(first));
        let before = policy.route_revision();
        assert_eq!(resolve(next.clone()), Ok(next.clone()));
        let after = policy.route_revision();
        assert_ne!(before, after);
        assert_eq!(resolve(next.clone()), Ok(next));
        assert_eq!(policy.route_revision(), after);
    }
}

#[test]
fn unchanged_manual_requests_can_complete_in_reverse_order() {
    let policy = Policy::default();
    let scope = configure(&policy, 1);
    let manual = routes(&["http://manual.invalid:8080"]);
    let no_pac = || panic!("manual route must not evaluate PAC");

    let first = policy.resolve_scoped(TARGET, scope, Mode::Manual, no_pac, || {
        let current = configure(&policy, 1);
        assert_eq!(
            policy.resolve_scoped(TARGET, current, Mode::Manual, no_pac, || Ok(manual.clone())),
            Ok(manual.clone())
        );
        Ok(manual.clone())
    });
    assert_eq!(first, Ok(manual));
}

#[test]
fn superseded_observation_cannot_admit_a_direct_pool() {
    let policy = Policy::default();
    let first = configure(&policy, 1);
    let current = configure(&policy, 2);
    assert_eq!(
        policy.resolve_scoped(
            TARGET,
            current,
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || { Ok(routes(&["direct://"])) }
        ),
        Ok(routes(&["direct://"]))
    );
    assert!(policy.observation(Some(current)).0);
    assert!(!policy.observation(Some(first)).0);
    assert!(!policy.observation(None).0);
}

mod transition_tests {
    use super::*;

    fn direct() -> Vec<String> {
        vec!["direct://".to_owned()]
    }

    fn proxy() -> Vec<String> {
        vec!["http://discovered.invalid:8080".to_owned()]
    }

    #[test]
    fn superseded_discovery_refresh_does_not_withdraw_the_new_scope() {
        let policy = Policy::default();
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || Ok(direct())
            ),
            Ok(direct())
        );
        policy.state.lock().unwrap().absent_until = Some(Instant::now());
        let revoked = std::cell::Cell::new(false);
        assert!(!policy.refresh(
            || {
                policy.invalidate();
                assert_eq!(
                    policy.resolve(Mode::Discover, || Ok(proxy()), || panic!("PAC answered")),
                    Ok(proxy())
                );
                Err(Failure::Internal)
            },
            || revoked.set(true)
        ));
        assert!(!revoked.get());
    }

    #[test]
    fn returning_proxy_changes_route_after_intervening_manual_resolution() {
        for failure in [Failure::WinHttp(12180), Failure::Timeout] {
            let policy = Policy::default();
            assert_eq!(
                policy.resolve(Mode::Discover, || Err(failure), || Ok(direct())),
                Ok(direct())
            );
            let revision = policy.route_revision();
            let manual = || Ok(vec!["http://manual.invalid:8080".to_owned()]);
            assert_eq!(
                policy.resolve(Mode::Manual, || panic!("manual route"), manual),
                manual()
            );
            assert_eq!(policy.route_revision(), revision);
            assert_eq!(
                policy.resolve(
                    Mode::Discover,
                    || Ok(proxy()),
                    || panic!("PAC returned a route")
                ),
                Ok(proxy())
            );
            assert_ne!(policy.route_revision(), revision, "{failure:?}");
        }
    }

    #[test]
    fn late_changed_success_for_the_same_target_cannot_replace_the_newer_route() {
        let older = [Mode::Discover, Mode::PacUrl].map(|mode| {
            let policy = Policy::default();
            let target = Some("https://same.invalid/resource");
            let refused = || panic!("PAC answered");
            policy.resolve_target(
                target,
                mode,
                || {
                    assert_eq!(
                        policy.resolve_target(target, mode, || Ok(proxy()), refused),
                        Ok(proxy())
                    );
                    Ok(direct())
                },
                refused,
            )
        });
        assert_eq!(older, [Err(FAILED), Err(FAILED)]);
    }

    #[test]
    fn concurrent_pac_answers_keep_identical_and_other_target_routes() {
        for mode in [Mode::Discover, Mode::PacUrl] {
            for same_target in [true, false] {
                let policy = Policy::default();
                let first = Some("https://first.invalid/");
                let second = if same_target {
                    first
                } else {
                    Some("https://second.invalid/")
                };
                let expected = if same_target { proxy() } else { direct() };
                let refused = || panic!("PAC answered");
                let older = policy.resolve_target(
                    first,
                    mode,
                    || {
                        assert_eq!(
                            policy.resolve_target(second, mode, || Ok(proxy()), refused),
                            Ok(proxy())
                        );
                        Ok(expected.clone())
                    },
                    refused,
                );
                assert_eq!(older, Ok(expected));
            }
        }
    }

    #[test]
    fn late_absence_does_not_replace_a_successful_automatic_lookup() {
        for other_routes in [proxy(), direct()] {
            let policy = Policy::default();
            let late_absence = policy.resolve_target(
                Some("https://late.invalid/"),
                Mode::Discover,
                || {
                    assert_eq!(
                        policy.resolve_target(
                            Some("https://winner.invalid/"),
                            Mode::Discover,
                            || Ok(other_routes.clone()),
                            || panic!("PAC answered")
                        ),
                        Ok(other_routes)
                    );
                    Err(Failure::WinHttp(12180))
                },
                || Ok(direct()),
            );
            assert_eq!(late_absence, Err(FAILED));
            assert!(!policy.pool_eligible());
            assert_eq!(
                policy.resolve(
                    Mode::Discover,
                    || Ok(proxy()),
                    || panic!("must look up the next destination")
                ),
                Ok(proxy())
            );
        }
    }

    #[test]
    fn successful_automatic_lookup_clears_an_overlapping_absence() {
        let policy = Policy::default();
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || {
                    assert_eq!(
                        policy.resolve(
                            Mode::Discover,
                            || Err(Failure::WinHttp(12180)),
                            || Ok(direct())
                        ),
                        Ok(direct())
                    );
                    Ok(proxy())
                },
                || panic!("PAC answered")
            ),
            Ok(proxy())
        );
        assert!(!policy.pool_eligible());
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Ok(proxy()),
                || panic!("must look up the next destination")
            ),
            Ok(proxy())
        );
    }

    #[test]
    fn fallback_read_cannot_return_direct_after_automatic_discovery_succeeds() {
        let policy = Policy::default();
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || {
                    policy.state.lock().unwrap().absent_until = Some(Instant::now());
                    assert_eq!(
                        policy.resolve(Mode::Discover, || Ok(proxy()), || panic!("PAC answered")),
                        Ok(proxy())
                    );
                    Ok(direct())
                },
            ),
            Err(FAILED)
        );
        assert!(!policy.pool_eligible());
    }
}
