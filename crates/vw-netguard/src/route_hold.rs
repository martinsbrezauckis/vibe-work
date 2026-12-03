//! Shared Windows direct-transport hold for a pending automatic proxy refresh.
//! Serializes connect and byte-I/O polls with refresh start; each hold expires after 300 ms without revocation.
use crate::stream::Stream;
use std::future::{Future, poll_fn};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, futures::OwnedNotified};

type Waiter = Pin<Box<OwnedNotified>>;
const MAX_HOLD: Duration = Duration::from_millis(300);

#[derive(Default)]
struct State {
    holds: Vec<(u64, Instant)>,
    next_hold: u64,
    epoch: u64,
}
#[derive(Default)]
pub(crate) struct Gate {
    state: Mutex<State>,
    changed: Arc<Notify>,
}
/// One refresh's pause. Completion and its watchdog can release only this token.
pub(crate) struct Hold {
    gate: Arc<Gate>,
    id: u64,
}
impl Drop for Hold {
    fn drop(&mut self) {
        self.gate.release(self.id);
    }
}

/// Why a stream or a connect was stopped: a changed proxy-detection result withdrew its route.
#[derive(Debug)]
pub(crate) struct Withdrawn;
impl std::fmt::Display for Withdrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("network route changed")
    }
}
impl std::error::Error for Withdrawn {}

/// Whether `error` is a withdrawn route, not a failed connection.
pub(crate) fn withdrawn(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<Withdrawn>().is_some())
}

#[derive(Clone)]
pub(crate) struct Permit {
    gate: Arc<Gate>,
    epoch: u64,
}

/// The one gate every direct stream shares: the refresh worker holds and revokes it.
pub(crate) fn global() -> Arc<Gate> {
    #[cfg(test)]
    if let Some(own) = OWN_GATE.with(|own| own.borrow().clone()) {
        return own;
    }
    process_gate()
}

fn process_gate() -> Arc<Gate> {
    static GATE: std::sync::OnceLock<Arc<Gate>> = std::sync::OnceLock::new();
    GATE.get_or_init(|| Arc::new(Gate::default())).clone()
}

#[cfg(test)]
thread_local! {
    static OWN_GATE: std::cell::RefCell<Option<Arc<Gate>>> = const { std::cell::RefCell::new(None) };
}

/// A gate for the calling test thread only. A test that holds or revokes the process-wide gate would pause or
/// cut the direct streams of every test running in parallel; with this one it cannot. A test must use a
/// single-threaded runtime so that its tasks run on the thread that created it.
#[cfg(test)]
pub(crate) struct OwnGate(Arc<Gate>);

#[cfg(test)]
impl OwnGate {
    pub(crate) fn new() -> Self {
        let gate = Arc::new(Gate::default());
        OWN_GATE.with(|own| *own.borrow_mut() = Some(gate.clone()));
        Self(gate)
    }
}

#[cfg(test)]
impl std::ops::Deref for OwnGate {
    type Target = Arc<Gate>;
    fn deref(&self) -> &Arc<Gate> {
        &self.0
    }
}

#[cfg(test)]
impl Drop for OwnGate {
    fn drop(&mut self) {
        OWN_GATE.with(|own| *own.borrow_mut() = None);
    }
}

impl Gate {
    pub(crate) fn permit(self: &Arc<Self>) -> Permit {
        let epoch = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .epoch;
        Permit {
            gate: self.clone(),
            epoch,
        }
    }

    pub(crate) fn hold(self: &Arc<Self>) -> Hold {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let id = state.next_hold;
        state.next_hold = state.next_hold.wrapping_add(1);
        let deadline = Instant::now() + MAX_HOLD;
        state.holds.push((id, deadline));
        drop(state);
        let weak = Arc::downgrade(self);
        // One watchdog per refresh, independent of the blocking native worker. A late
        // completion or watchdog cannot release another refresh's token.
        if std::thread::Builder::new()
            .name("proxy-refresh-hold".into())
            .spawn(move || {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                if let Some(gate) = weak.upgrade() {
                    gate.release(id);
                }
            })
            .is_err()
        {
            // If the timer cannot start, retain the old flowing behavior instead of
            // creating an unbounded pause. The eventual probe can still revoke.
            self.release(id);
            tracing::warn!("the proxy refresh hold timer could not start");
        }
        Hold {
            gate: self.clone(),
            id,
        }
    }

    fn release(&self, id: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let previous = state.holds.len();
        state.holds.retain(|(active, _)| *active != id);
        let released = state.holds.len() != previous;
        drop(state);
        if released {
            self.changed.notify_waiters();
        }
    }

    pub(crate) fn revoke(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.epoch = state.epoch.wrapping_add(1);
        drop(state);
        self.changed.notify_waiters();
    }
}

impl Permit {
    fn waiter(&self) -> Waiter {
        Box::pin(self.gate.changed.clone().notified_owned())
    }

    fn poll<T>(
        &self,
        waiter: &mut Waiter,
        cx: &mut Context<'_>,
        operation: impl FnOnce(&mut Context<'_>) -> Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        let state = self
            .gate
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.epoch != self.epoch {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                Withdrawn,
            )));
        }
        // Check deadlines here too: a delayed watchdog cannot keep a polled stream
        // paused. The normal, empty-hold path needs no clock read.
        let held = !state.holds.is_empty() && {
            let now = Instant::now();
            state.holds.iter().any(|(_, deadline)| *deadline > now)
        };
        if held {
            // Register before releasing the same mutex that resume takes. A completed
            // waiter from an earlier hold must be replaced before returning Pending.
            while waiter.as_mut().poll(cx).is_ready() {
                *waiter = self.waiter();
            }
            return Poll::Pending;
        }
        // The refresh cannot start between this check and the socket's poll. A future
        // that is Pending keeps no gate lock, so refresh never waits for network I/O.
        let result = operation(cx);
        drop(state);
        result
    }

    pub(crate) fn wrap(self, stream: Stream) -> Stream {
        Box::new(HeldStream {
            read: self.waiter(),
            write: self.waiter(),
            permit: self,
            stream,
        })
    }

    pub(crate) async fn connect(self, address: SocketAddr) -> std::io::Result<Stream> {
        let connecting = tokio::net::TcpStream::connect(address);
        tokio::pin!(connecting);
        let mut waiter = self.waiter();
        let stream =
            poll_fn(|cx| self.poll(&mut waiter, cx, |cx| connecting.as_mut().poll(cx))).await?;
        Ok(self.wrap(Box::new(stream)))
    }
}

struct HeldStream {
    stream: Stream,
    permit: Permit,
    read: Waiter,
    write: Waiter,
}
impl AsyncRead for HeldStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let Self {
            stream,
            permit,
            read,
            ..
        } = self.get_mut();
        permit.poll(read, cx, |cx| Pin::new(&mut **stream).poll_read(cx, buffer))
    }
}
impl AsyncWrite for HeldStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let Self {
            stream,
            permit,
            write,
            ..
        } = self.get_mut();
        permit.poll(write, cx, |cx| {
            Pin::new(&mut **stream).poll_write(cx, buffer)
        })
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let Self {
            stream,
            permit,
            write,
            ..
        } = self.get_mut();
        permit.poll(write, cx, |cx| Pin::new(&mut **stream).poll_flush(cx))
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let Self {
            stream,
            permit,
            write,
            ..
        } = self.get_mut();
        permit.poll(write, cx, |cx| Pin::new(&mut **stream).poll_shutdown(cx))
    }
}

#[cfg(test)]
#[path = "route_hold_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "route_hold_limit_tests.rs"]
mod limit_tests;
