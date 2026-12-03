//! Direct socket and duplex transport checks for the shared refresh hold, with two concurrent streams.
//! Uses local TCP and in-memory peers; no desktop proxy changes or provider calls.
use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn two_direct_streams_hold_reads_and_writes_then_resume() {
    let gate = Arc::new(Gate::default());
    let mut streams = Vec::new();
    for _ in 0..2 {
        let (io, peer) = tokio::io::duplex(1024);
        streams.push((gate.permit().wrap(Box::new(io)), peer));
    }
    let hold = gate.hold();
    let mut outcomes = Vec::new();
    for (io, peer) in &mut streams {
        peer.write_all(b"reply").await.unwrap();
        let read_blocked = tokio::time::timeout(Duration::from_millis(30), io.read_u8())
            .await
            .is_err();
        let write_blocked =
            tokio::time::timeout(Duration::from_millis(30), io.write_all(b"request"))
                .await
                .is_err();
        outcomes.push((read_blocked, write_blocked));
    }
    drop(hold);
    assert_eq!(
        outcomes,
        vec![(true, true); 2],
        "direct transport moved bytes during discovery"
    );
    for (mut io, mut peer) in streams {
        let mut response = [0; 5];
        io.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"reply");
        io.write_all(b"request").await.unwrap();
        let mut request = [0; 7];
        peer.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, b"request");
    }
}

#[tokio::test]
async fn a_changed_discovery_cannot_release_old_stream_bytes() {
    let gate = Arc::new(Gate::default());
    let (io, mut peer) = tokio::io::duplex(1024);
    let mut stream = gate.permit().wrap(Box::new(io));
    let hold = gate.hold();
    peer.write_all(b"old").await.unwrap();
    gate.revoke();
    drop(hold);
    assert!(
        stream.write_all(b"secret").await.is_err(),
        "old direct stream sent after a changed discovery"
    );
    assert!(
        stream.read_u8().await.is_err(),
        "old direct stream consumed after a changed discovery"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.read_u8())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn direct_socket_creation_waits_for_the_refresh_result() {
    let gate = Arc::new(Gate::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let permit = gate.permit();
    let hold = gate.hold();
    let connecting = tokio::spawn(async move { permit.connect(address).await });
    let premature = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
    drop(hold);
    let connected = tokio::time::timeout(Duration::from_secs(2), connecting)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let opened_while_held = premature.is_ok();
    if !opened_while_held {
        let _ = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
    }
    drop(connected);
    assert!(
        !opened_while_held,
        "a direct TCP socket opened during discovery"
    );
}

#[tokio::test]
async fn a_changed_discovery_refuses_a_waiting_direct_connect() {
    let gate = Arc::new(Gate::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let permit = gate.permit();
    let hold = gate.hold();
    let connecting = tokio::spawn(async move { permit.connect(address).await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    gate.revoke();
    drop(hold);
    let result = tokio::time::timeout(Duration::from_secs(2), connecting)
        .await
        .unwrap()
        .unwrap();
    assert!(
        result.is_err(),
        "a stale direct connect opened after a new proxy appeared"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_test_gate_pauses_only_the_thread_that_owns_it() {
    let own = OwnGate::new();
    let (io, mut peer) = tokio::io::duplex(1024);
    let mut mine = global().permit().wrap(Box::new(io));
    let hold = own.hold();
    peer.write_all(b"r").await.unwrap();
    let paused = tokio::time::timeout(Duration::from_millis(30), mine.read_u8())
        .await
        .is_err();
    // A test running in parallel on another thread keeps using the process-wide gate.
    let other = std::thread::spawn(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (io, mut peer) = tokio::io::duplex(1024);
                let mut stream = global().permit().wrap(Box::new(io));
                peer.write_all(b"r").await.unwrap();
                tokio::time::timeout(Duration::from_millis(200), stream.read_u8()).await
            })
    });
    let other = other.join().unwrap();
    drop(hold);
    assert!(paused, "a test gate must pause its own thread's streams");
    assert!(
        matches!(other, Ok(Ok(b'r'))),
        "a test gate paused the streams of another thread"
    );
}
