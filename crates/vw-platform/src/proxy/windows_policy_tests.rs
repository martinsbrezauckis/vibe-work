//! Decision-table regressions for the native Windows adapter; all run without `WinHTTP` on Linux.
//! Fake lookup/fallback closures check selection, failure boundaries and repeat-connection latency.
use super::*;
use std::cell::Cell;
use std::sync::Arc;

fn manual(set: bool) -> Result<Vec<String>, &'static str> {
    if set {
        crate::proxy::manual::routes("https://example.test/", "proxy.test:8080", "")
    } else {
        Ok(vec!["direct://".into()])
    }
}

#[test]
fn automatic_settings_and_outcomes_select_routes() {
    let found = Ok(vec!["http://pac.test:80".into(), "direct://".into()]);
    // SDK errors: no WPAD, WPAD DNS failure, PAC download failure (including 404), timeout.
    let outcomes = [
        (found.clone(), false),
        (Err(Failure::WinHttp(12180)), true),
        (Err(Failure::WinHttp(12007)), true),
        (Err(Failure::WinHttp(12167)), true),
        (Err(Failure::WinHttp(12002)), true),
        (Err(Failure::Timeout), true),
        (Err(Failure::WinHttp(12166)), false), // downloaded PAC failed to evaluate
        (Err(Failure::WinHttp(12178)), false), // resolver service unavailable
        (Err(Failure::WinHttp(12015)), false), // authentication required
        (Err(Failure::WinHttp(5)), false),     // access denied
        (Err(Failure::Internal), false),
    ];
    for auto_detect in [false, true] {
        for pac_url in [false, true] {
            for manual_set in [false, true] {
                for (outcome, absent) in &outcomes {
                    let mode = Mode::from_settings(auto_detect, pac_url);
                    let expected = if !pac_url && (!auto_detect || *absent) {
                        manual(manual_set)
                    } else {
                        outcome.clone().map_err(|_| FAILED)
                    };
                    assert_eq!(
                        Policy::default().resolve(mode, || outcome.clone(), || manual(manual_set)),
                        expected,
                        "auto={auto_detect}, pac={pac_url}, manual={manual_set}, outcome={outcome:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn overlapping_manual_requests_for_same_url_both_keep_the_proxy() {
    use std::sync::mpsc;
    let policy = Arc::new(Policy::default());
    let (started, ready) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let first_policy = Arc::clone(&policy);
    let first = std::thread::spawn(move || {
        first_policy.resolve(
            Mode::Manual,
            || panic!("manual must not evaluate PAC"),
            || {
                started.send(()).unwrap();
                proceed.recv_timeout(Duration::from_secs(2)).unwrap();
                manual(true)
            },
        )
    });
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    // The second request is for the same URL and completes first.
    let second = policy.resolve(
        Mode::Manual,
        || panic!("manual must not evaluate PAC"),
        || manual(true),
    );
    release.send(()).unwrap();
    let first = first.join().unwrap();
    assert_eq!(first, manual(true));
    assert_eq!(second, manual(true));
}

#[test]
fn negative_discovery_skips_repeat_lookup_but_reads_current_manual_routes() {
    let policy = Policy::default();
    let calls = Cell::new(0);
    for manual_set in [false, true, false] {
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || {
                    calls.set(calls.get() + 1);
                    Err(Failure::WinHttp(12180))
                },
                || manual(manual_set),
            ),
            manual(manual_set)
        );
    }
    assert_eq!(calls.get(), 1, "WPAD must not run on every connection");
}

#[test]
fn every_discovery_miss_is_cached_and_expires() {
    for error in [
        Failure::WinHttp(12180),
        Failure::WinHttp(12007),
        Failure::WinHttp(12167),
        Failure::WinHttp(12002),
        Failure::Timeout,
    ] {
        let policy = Policy::default();
        assert_eq!(
            policy.resolve(Mode::Discover, || Err(error), || manual(false)),
            manual(false)
        );
        let deadline = policy.state.lock().unwrap().absent_until.unwrap();
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(remaining <= Duration::from_secs(300));
        assert!(remaining > Duration::from_secs(290));
        assert_eq!(
            policy.resolve(Mode::Discover, || panic!("cached miss"), || manual(true)),
            manual(true)
        );
        policy.state.lock().unwrap().absent_until = Some(Instant::now());
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Ok(vec!["http://new-network:80".into()]),
                || panic!("PAC found")
            ),
            Ok(vec!["http://new-network:80".into()])
        );
    }
}

#[test]
fn negative_discovery_expiry_is_dated_from_probe_start() {
    let policy = Policy::default();
    let started = Instant::now();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || {
                std::thread::sleep(Duration::from_millis(80));
                Err(Failure::WinHttp(12180))
            },
            || manual(false)
        ),
        manual(false)
    );
    let until = policy.state.lock().unwrap().absent_until.unwrap();
    assert!(
        until <= started + NEGATIVE_TTL + Duration::from_millis(10),
        "cached absence outlived five minutes from the probe start"
    );
}

#[test]
fn background_refresh_does_not_hold_a_send_and_failure_closes_direct() {
    let policy = Arc::new(Policy::default());
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || manual(false)
        ),
        manual(false)
    );
    policy.state.lock().unwrap().absent_until = Some(Instant::now() + Duration::from_secs(2));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let worker_policy = Arc::clone(&policy);
    let worker = std::thread::spawn(move || {
        let _ = worker_policy.refresh(
            || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Err(Failure::Internal)
            },
            || {},
        );
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let (fresh_tx, fresh_rx) = std::sync::mpsc::channel();
    let fresh_policy = Arc::clone(&policy);
    let fresh_request = std::thread::spawn(move || {
        let started = Instant::now();
        let result = fresh_policy.resolve(
            Mode::Discover,
            || panic!("a fresh negative may not run a probe"),
            || manual(false),
        );
        let _ = fresh_tx.send((result, started.elapsed()));
    });
    let fresh = fresh_rx.recv_timeout(Duration::from_secs(1));
    let fresh_ok = fresh.as_ref().is_ok_and(|(result, elapsed)| {
        result == &Err(FAILED) && *elapsed < Duration::from_millis(100)
    });
    if !fresh_ok {
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        let _ = fresh_request.join();
        panic!("a fresh request waited for or used a stale negative during refresh");
    }
    let (fresh_result, fresh_elapsed) = fresh.unwrap();
    assert_eq!(fresh_result, Err(FAILED));
    assert!(fresh_elapsed < Duration::from_millis(100));
    fresh_request.join().unwrap();
    std::thread::sleep(Duration::from_millis(2100));
    let (expired_tx, expired_rx) = std::sync::mpsc::channel();
    let expired_policy = Arc::clone(&policy);
    let expired_request = std::thread::spawn(move || {
        let started = Instant::now();
        let result = expired_policy.resolve(
            Mode::Discover,
            || panic!("an expired negative may not wait for a pending refresh"),
            || manual(false),
        );
        let _ = expired_tx.send((result, started.elapsed()));
    });
    let expired = expired_rx.recv_timeout(Duration::from_secs(1));
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    let _ = expired_request.join();
    let (expired_result, expired_elapsed) =
        expired.expect("an expired request waited for the background refresh");
    assert_eq!(expired_result, Err(FAILED));
    assert!(expired_elapsed < Duration::from_millis(100));
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || panic!("a failed refresh may not become direct"),
            || manual(false)
        ),
        Err(FAILED)
    );
}

#[test]
fn background_refresh_that_finds_a_proxy_revokes_cached_absence() {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || manual(false)
        ),
        manual(false)
    );
    policy.state.lock().unwrap().absent_until = Some(Instant::now() + Duration::from_millis(100));
    let _ = policy.refresh(|| Ok(vec!["http://found.test:8080".into()]), || {});
    assert!(policy.state.lock().unwrap().absent_until.is_none());
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Ok(vec!["http://found.test:8080".into()]),
            || panic!("discovered proxy must not use manual fallback")
        ),
        Ok(vec!["http://found.test:8080".into()])
    );
}

#[test]
fn changed_or_uncertain_refresh_closes_tunnel_before_publication() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for outcome in [
        Ok(vec!["http://found.test:8080".into()]),
        Err(Failure::Internal),
    ] {
        let policy = Arc::new(Policy::default());
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || manual(false)
            ),
            manual(false)
        );
        policy.state.lock().unwrap().absent_until =
            Some(Instant::now() + Duration::from_millis(100));
        assert!(policy.pool_eligible());
        let old_tunnel = Arc::new(AtomicBool::new(true));
        let (observed_tx, observed_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let worker_policy = Arc::clone(&policy);
        let worker_tunnel = Arc::clone(&old_tunnel);
        let worker = std::thread::spawn(move || {
            worker_policy.refresh(
                || {
                    observed_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    outcome
                },
                || worker_tunnel.store(false, Ordering::SeqCst),
            )
        });
        observed_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // A pending probe has not changed the route. Existing streams remain live,
        // while fresh pooled admission waits until its result is published.
        let admitted_old_byte = old_tunnel.load(Ordering::SeqCst);
        let pooled_admission = policy.pool_eligible();
        release_tx.send(()).unwrap();
        assert!(worker.join().unwrap());
        assert!(
            admitted_old_byte,
            "starting a probe must not revoke an active SSE tunnel"
        );
        assert!(
            !pooled_admission,
            "a new pooled send was admitted during refresh"
        );
        assert!(!policy.pool_eligible());
        assert!(!old_tunnel.load(Ordering::SeqCst));
    }
}

#[test]
fn refresh_refuses_new_direct_and_revokes_only_changed_or_uncertain_results() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    for (case, outcome) in [
        Ok(vec!["http://found.test:8080".into()]),
        Err(Failure::Internal),
        Err(Failure::WinHttp(12180)),
    ]
    .into_iter()
    .enumerate()
    {
        let policy = Arc::new(Policy::default());
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || manual(false)
            ),
            manual(false)
        );
        policy.state.lock().unwrap().absent_until = Some(Instant::now() + Duration::from_secs(1));
        let tunnel = Arc::new(AtomicBool::new(true));
        let revocations = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker_policy = Arc::clone(&policy);
        let worker_tunnel = Arc::clone(&tunnel);
        let worker_revocations = Arc::clone(&revocations);
        let worker = std::thread::spawn(move || {
            let refreshed = worker_policy.refresh(
                || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    outcome
                },
                || {
                    // This obtains the policy lock: callback invocation under that lock
                    // would deadlock instead of reaching the completion channel.
                    assert!(!worker_policy.pool_eligible());
                    worker_tunnel.store(false, Ordering::SeqCst);
                    worker_revocations.fetch_add(1, Ordering::SeqCst);
                },
            );
            done_tx.send(refreshed).unwrap();
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(tunnel.load(Ordering::SeqCst));
        assert_eq!(revocations.load(Ordering::SeqCst), 0);
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || panic!("must not probe"),
                || panic!("stale DIRECT")
            ),
            Err(FAILED)
        );
        release_tx.send(()).unwrap();
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();
        let changed_or_uncertain = case < 2;
        assert_eq!(
            revocations.load(Ordering::SeqCst),
            usize::from(changed_or_uncertain)
        );
        assert_eq!(tunnel.load(Ordering::SeqCst), !changed_or_uncertain);
        match case {
            0 => assert_eq!(
                policy.resolve(
                    Mode::Discover,
                    || Ok(vec!["http://found.test:8080".into()]),
                    || panic!("found proxy must not become DIRECT")
                ),
                Ok(vec!["http://found.test:8080".into()])
            ),
            1 => assert_eq!(
                policy.resolve(
                    Mode::Discover,
                    || panic!("failed refresh must refuse"),
                    || manual(false)
                ),
                Err(FAILED)
            ),
            _ => assert_eq!(
                policy.resolve(
                    Mode::Discover,
                    || panic!("fresh absence should be cached"),
                    || manual(false)
                ),
                manual(false)
            ),
        }
    }
}

#[test]
fn skipped_refresh_does_not_close_active_tunnel() {
    let policy = Policy::default();
    let closed = Cell::new(false);
    assert!(!policy.refresh(
        || panic!("no negative cache to refresh"),
        || closed.set(true)
    ));
    assert!(!closed.get());
}

#[test]
fn failed_background_refresh_refuses_once_then_retries_a_fresh_probe() {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || manual(false)
        ),
        manual(false)
    );
    policy.state.lock().unwrap().absent_until = Some(Instant::now() + Duration::from_millis(100));
    assert!(policy.refresh(|| Err(Failure::Internal), || {}));
    assert!(!policy.pool_eligible());
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || panic!("failed refresh must refuse first"),
            || manual(false)
        ),
        Err(FAILED)
    );
    let mut probes = 0;
    let recovered = policy.resolve(
        Mode::Discover,
        || {
            probes += 1;
            Ok(vec!["http://recovered.test:8080".into()])
        },
        || panic!("a fresh proxy route must not fall back to direct"),
    );
    assert_eq!(recovered, Ok(vec!["http://recovered.test:8080".into()]));
    assert_eq!(probes, 1);
    assert!(!policy.pool_eligible());
}

#[test]
fn configured_pac_ignores_and_clears_negative_cache() {
    let policy = Policy::default();
    for outcome in [
        Ok(vec!["http://configured:80".into()]),
        Err(Failure::WinHttp(12167)),
        Err(Failure::Timeout),
    ] {
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || manual(false)
            ),
            manual(false)
        );
        assert_eq!(
            policy.resolve(
                Mode::PacUrl,
                || outcome.clone(),
                || panic!("configured PAC must not fall back")
            ),
            outcome.map_err(|_| FAILED)
        );
        assert!(policy.state.lock().unwrap().absent_until.is_none());
    }
}

#[test]
fn disabling_discovery_clears_cache_and_manual_bypass_is_preserved() {
    let policy = Policy::default();
    let bypass = || crate::proxy::manual::routes("https://inside.corp/", "proxy:80", "*.corp");
    assert_eq!(
        policy.resolve(Mode::Discover, || Err(Failure::WinHttp(12180)), bypass),
        manual(false)
    );
    assert_eq!(
        policy.resolve(Mode::Manual, || panic!("disabled"), bypass),
        manual(false)
    );
    assert!(policy.state.lock().unwrap().absent_until.is_none());
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Ok(vec!["http://pac:80".into()]),
            || panic!("PAC found")
        ),
        Ok(vec!["http://pac:80".into()])
    );
}

#[test]
fn successful_per_url_routes_and_unexpected_errors_are_not_cached() {
    let policy = Policy::default();
    for outcome in [
        Ok(vec!["http://first:80".into()]),
        Err(Failure::Internal),
        Ok(vec!["direct://".into()]),
        Err(Failure::WinHttp(12166)),
    ] {
        assert_eq!(
            policy.resolve(Mode::Discover, || outcome.clone(), || panic!("no fallback")),
            outcome.map_err(|_| FAILED)
        );
        assert!(policy.state.lock().unwrap().absent_until.is_none());
    }
}

#[test]
fn fallback_failure_remains_closed_including_with_a_cached_miss() {
    let policy = Policy::default();
    for _ in 0..2 {
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || Err("default settings unavailable")
            ),
            Err("default settings unavailable")
        );
    }
}

#[test]
fn concurrent_connections_use_cached_negative_discovery() {
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(Mode::Discover, || Err(Failure::Timeout), || manual(false)),
        manual(false)
    );
    let calls = AtomicUsize::new(0);
    let barrier = Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                barrier.wait();
                assert_eq!(
                    policy.resolve(
                        Mode::Discover,
                        || {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Err(Failure::Timeout)
                        },
                        || manual(false)
                    ),
                    manual(false)
                );
            });
        }
    });
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn per_url_pac_lookups_do_not_serialize_behind_the_cache_lock() {
    use std::sync::mpsc;
    let policy = Policy::default();
    let (entered, waiting) = mpsc::channel();
    let (release, released) = mpsc::channel();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            policy.resolve(
                Mode::Discover,
                move || {
                    entered.send(()).unwrap();
                    // A second native lookup must run while this one waits for its own PAC answer.
                    released.recv_timeout(Duration::from_secs(2)).unwrap();
                    Ok(vec!["http://first:80".into()])
                },
                || panic!("no fallback"),
            )
        });
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        let second = policy.resolve(
            Mode::Discover,
            || {
                let _ = release.send(());
                Ok(vec!["http://second:80".into()])
            },
            || panic!("no fallback"),
        );
        assert_eq!(first.join().unwrap(), Ok(vec!["http://first:80".into()]));
        assert_eq!(second, Ok(vec!["http://second:80".into()]));
    });
}

#[test]
fn unchanged_negative_refresh_keeps_active_route_and_two_chats_alive() {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || manual(false)
        ),
        manual(false)
    );
    policy.state.lock().unwrap().absent_until = Some(Instant::now() + Duration::from_secs(1));
    let (route, mut first_chat) = tokio::sync::watch::channel(true);
    let mut second_chat = route.subscribe();
    first_chat.borrow_and_update();
    second_chat.borrow_and_update();
    assert!(policy.refresh(
        || {
            assert!(
                !policy.pool_eligible(),
                "new pooled admission must wait during refresh"
            );
            assert!(
                !first_chat.has_changed().unwrap(),
                "starting a probe is not a route change"
            );
            Err(Failure::WinHttp(12180))
        },
        || {
            route.send_replace(true);
        },
    ));
    assert!(
        !first_chat.has_changed().unwrap(),
        "unchanged WPAD result revoked first chat"
    );
    assert!(
        !second_chat.has_changed().unwrap(),
        "unchanged WPAD result revoked second chat"
    );
    assert!(policy.pool_eligible());
}

#[test]
fn synchronous_proxy_discovery_after_expiry_changes_the_route_revision() {
    for result in [
        Ok(vec!["http://found.test:8080".into()]),
        Err(Failure::Internal),
    ] {
        let policy = Policy::default();
        assert_eq!(
            policy.resolve(
                Mode::Discover,
                || Err(Failure::WinHttp(12180)),
                || manual(false)
            ),
            manual(false)
        );
        let direct_revision = policy.route_revision();
        policy.state.lock().unwrap().absent_until = Some(Instant::now());
        let _ = policy.resolve(Mode::Discover, || result, || panic!("must not fall back"));
        assert_ne!(
            policy.route_revision(),
            direct_revision,
            "a discovered or unconfirmed route must revoke old direct streams"
        );
    }
}
