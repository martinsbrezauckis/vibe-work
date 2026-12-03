//! A stalled discovery cannot freeze direct bytes indefinitely; its eventual result still withdraws the old route.
//! Uses controlled blocking workers and byte-stream peers, with explicit worker cleanup even on a RED run.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn a_slow_proxy_probe_releases_bytes_before_its_changed_result() {
    let gate = Arc::new(Gate::default());
    let (io, mut peer) = tokio::io::duplex(1024);
    let mut stream = gate.permit().wrap(Box::new(io));
    let returned = Arc::new(AtomicBool::new(false));
    let worker_returned = returned.clone();
    let worker_gate = gate.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let hold = worker_gate.hold();
        started_tx.send(Instant::now()).unwrap();
        std::thread::sleep(Duration::from_secs(2));
        worker_gate.revoke();
        worker_returned.store(true, Ordering::SeqCst);
        drop(hold);
    });
    let started = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    peer.write_all(b"r").await.unwrap();
    let read = tokio::time::timeout(Duration::from_millis(800), stream.read_u8()).await;
    let elapsed = started.elapsed();
    let flowed_before_result = matches!(read, Ok(Ok(b'r'))) && !returned.load(Ordering::SeqCst);
    let wrote_before_result = if flowed_before_result {
        stream.write_all(b"w").await.is_ok() && matches!(peer.read_u8().await, Ok(b'w'))
    } else {
        false
    };
    worker.join().unwrap();
    assert!(
        flowed_before_result,
        "a slow native probe froze the reply beyond the hold cap"
    );
    assert!(wrote_before_result, "the cap did not release writes");
    assert!(elapsed >= Duration::from_millis(200));
    assert!(elapsed < Duration::from_millis(600));
    eprintln!(
        "slow_probe_release_ms={:.3} probe_ms=2000",
        elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        stream.write_all(b"old").await.is_err(),
        "changed result did not withdraw the released old stream"
    );
    assert!(stream.read_u8().await.is_err());
}

#[tokio::test]
async fn an_unreturned_proxy_probe_leaves_existing_bytes_flowing_after_the_cap() {
    let gate = Arc::new(Gate::default());
    let (io, mut peer) = tokio::io::duplex(1024);
    let mut stream = gate.permit().wrap(Box::new(io));
    let returned = Arc::new(AtomicBool::new(false));
    let worker_returned = returned.clone();
    let worker_gate = gate.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (cleanup_tx, cleanup_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let hold = worker_gate.hold();
        started_tx.send(Instant::now()).unwrap();
        cleanup_rx.recv().unwrap();
        worker_returned.store(true, Ordering::SeqCst);
        drop(hold);
    });
    let started = started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    peer.write_all(b"r").await.unwrap();
    let read = tokio::time::timeout(Duration::from_millis(800), stream.read_u8()).await;
    let elapsed = started.elapsed();
    let flowed_while_unreturned = matches!(read, Ok(Ok(b'r'))) && !returned.load(Ordering::SeqCst);
    let wrote_while_unreturned = if flowed_while_unreturned {
        stream.write_all(b"w").await.is_ok() && matches!(peer.read_u8().await, Ok(b'w'))
    } else {
        false
    };
    // The fixture has no result before this explicit cleanup; never leave its worker behind on failure.
    cleanup_tx.send(()).unwrap();
    worker.join().unwrap();
    assert!(
        flowed_while_unreturned,
        "an unreturned native probe froze existing replies"
    );
    assert!(wrote_while_unreturned);
    assert!(elapsed >= Duration::from_millis(200));
    assert!(elapsed < Duration::from_millis(600));
    eprintln!(
        "unreturned_probe_release_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    );
    peer.write_all(b"after").await.unwrap();
    let mut after = [0; 5];
    stream.read_exact(&mut after).await.unwrap();
    assert_eq!(&after, b"after");
}

#[tokio::test]
async fn an_old_hold_deadline_cannot_release_a_later_refresh() {
    let gate = Arc::new(Gate::default());
    let (io, mut peer) = tokio::io::duplex(1024);
    let mut stream = gate.permit().wrap(Box::new(io));
    let previous = gate.hold();
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(previous);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let hold = gate.hold();
    let started = Instant::now();
    peer.write_all(b"r").await.unwrap();
    let premature = tokio::time::timeout(Duration::from_millis(230), stream.read_u8()).await;
    let resumed = if premature.is_err() {
        tokio::time::timeout(Duration::from_millis(400), stream.read_u8()).await
    } else {
        premature
    };
    let elapsed = started.elapsed();
    drop(hold);
    assert!(
        elapsed >= Duration::from_millis(250),
        "an older deadline released the newer hold"
    );
    assert!(
        matches!(resumed, Ok(Ok(b'r'))),
        "the later hold never reached its own bound"
    );
    assert!(elapsed < Duration::from_millis(600));
    eprintln!(
        "later_hold_release_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    );
}
