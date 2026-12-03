//! Refresh callbacks bracket native discovery and publication; a pending probe still refuses new lookups.
//! Uses deterministic policy callbacks; no operating-system settings or model calls.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn due_policy() -> Policy {
    let policy = Policy::default();
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || Err(Failure::WinHttp(12180)),
            || Ok(vec!["direct://".into()])
        ),
        Ok(vec!["direct://".into()])
    );
    policy.state.lock().unwrap().absent_until = Some(Instant::now() + Duration::from_secs(1));
    policy
}

#[test]
fn native_discovery_brackets_result_publication_with_hold_callbacks() {
    for result in [
        Err(Failure::WinHttp(12180)),
        Ok(vec!["http://found.test:80".into()]),
        Ok(vec!["direct://".into()]),
        Err(Failure::Internal),
    ] {
        let policy = due_policy();
        let held = AtomicBool::new(false);
        let revocations = AtomicUsize::new(0);
        let events = Mutex::new(Vec::new());
        let absent = matches!(result, Err(error) if error.proved_absent());
        assert!(policy.refresh_with_hold(
            || {
                assert!(
                    held.load(Ordering::SeqCst),
                    "native lookup started before existing direct connections were held"
                );
                assert!(!policy.pool_eligible());
                assert_eq!(
                    policy.resolve(
                        Mode::Discover,
                        || panic!("parallel lookup"),
                        || panic!("stale direct")
                    ),
                    Err(FAILED)
                );
                result
            },
            |value| {
                if !value {
                    assert_eq!(
                        policy.pool_eligible(),
                        absent,
                        "released before publication"
                    );
                }
                held.store(value, Ordering::SeqCst);
                events.lock().unwrap().push(value);
            },
            || {
                assert!(
                    held.load(Ordering::SeqCst),
                    "revoked after releasing direct streams"
                );
                revocations.fetch_add(1, Ordering::SeqCst);
            }
        ));
        assert!(!held.load(Ordering::SeqCst));
        assert_eq!(*events.lock().unwrap(), vec![true, false]);
        assert_eq!(revocations.load(Ordering::SeqCst), usize::from(!absent));
    }
}

#[test]
fn an_invalidated_refresh_always_releases_its_hold() {
    let policy = due_policy();
    let held = AtomicBool::new(false);
    let events = Mutex::new(Vec::new());
    assert!(!policy.refresh_with_hold(
        || {
            assert!(held.load(Ordering::SeqCst));
            policy.invalidate();
            Err(Failure::Internal)
        },
        |value| {
            held.store(value, Ordering::SeqCst);
            events.lock().unwrap().push(value);
        },
        || {}
    ));
    assert!(!held.load(Ordering::SeqCst));
    assert_eq!(*events.lock().unwrap(), vec![true, false]);
}

#[test]
fn an_unreturned_probe_keeps_new_discovery_lookups_closed_after_the_hold_window() {
    let policy = std::sync::Arc::new(due_policy());
    let worker_policy = policy.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (cleanup_tx, cleanup_rx) = std::sync::mpsc::channel();
    let returned = std::sync::Arc::new(AtomicBool::new(false));
    let worker_returned = returned.clone();
    let worker = std::thread::spawn(move || {
        worker_policy.refresh_with_hold(
            || {
                started_tx.send(()).unwrap();
                cleanup_rx.recv().unwrap();
                worker_returned.store(true, Ordering::SeqCst);
                Err(Failure::WinHttp(12180))
            },
            |_| {},
            || panic!("unchanged absence must not revoke"),
        )
    });
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    std::thread::sleep(Duration::from_millis(650));
    let result = policy.resolve(
        Mode::Discover,
        || panic!("must not run another probe"),
        || panic!("must not use cached direct"),
    );
    let unreturned = !returned.load(Ordering::SeqCst);
    cleanup_tx.send(()).unwrap();
    assert!(worker.join().unwrap());
    assert!(unreturned);
    assert_eq!(result, Err(FAILED));
    assert_eq!(
        policy.resolve(
            Mode::Discover,
            || panic!("cached absence"),
            || Ok(vec!["direct://".into()])
        ),
        Ok(vec!["direct://".into()])
    );
}
