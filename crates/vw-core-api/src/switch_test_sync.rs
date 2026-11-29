//! Test-only ordering and clock controls for switch application. No scheduler-speed assertions.
//! Depends on Tokio test time; used by the mock-channel switch regression tests.

use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};

const HANG_LIMIT: Duration = Duration::from_secs(60);

/// Poll a specific operation, rather than hoping a spawned task ran during a short sleep.
pub(super) async fn assert_pending<T>(mut future: Pin<&mut impl Future<Output = T>>) {
    std::future::poll_fn(|cx| {
        assert!(
            future.as_mut().poll(cx).is_pending(),
            "operation must remain pending"
        );
        Poll::Ready(())
    })
    .await;
}

/// Wait for a recorded RPC or a generation change; the deadline only detects a hung fixture.
pub(super) async fn until(mut ready: impl FnMut() -> bool) {
    hang_guard(async {
        while !ready() {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// Keep virtual time frozen unless the test explicitly advances it. The yielding watchdog stays
/// runnable, preventing Tokio's automatic jump to timers while real `spawn_blocking` file I/O finishes.
/// Its wall clock checks only for a hang; it never decides whether publication was fast enough.
pub(super) async fn hang_guard<T>(future: impl Future<Output = T>) -> T {
    let started = Instant::now();
    let watchdog = async {
        loop {
            assert!(
                started.elapsed() < HANG_LIMIT,
                "switch fixture hung for 60 seconds"
            );
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        result = future => result,
        () = watchdog => unreachable!(),
    }
}

/// Freeze time across real file I/O as well as mock RPCs; only explicit `advance` can expire a budget.
pub(super) async fn frozen<T>(future: impl Future<Output = T>) -> T {
    tokio::time::pause();
    let result = hang_guard(future).await;
    tokio::time::resume();
    result
}
