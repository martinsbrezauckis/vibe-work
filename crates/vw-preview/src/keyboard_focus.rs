//! A keyboard act's native focus lifetime, including cancellation. The engine schedules the actual restoration
//! on its UI thread and acknowledges it before an ordinary action answer is returned.
use std::time::Duration;

use tokio::sync::oneshot;

type Restore = Box<dyn FnOnce(bool) -> oneshot::Receiver<()> + Send>;

/// The saved focus of a native window, released at the end of one agent keyboard act.
pub struct KeyboardFocus(Option<Restore>);

impl KeyboardFocus {
    /// Constructs a scope with the engine's main-thread cleanup callback. Cancellation may leave
    /// page preparation in flight, so the callback receives `true` when the action was dropped.
    #[must_use]
    pub fn new(restore: impl FnOnce(bool) -> oneshot::Receiver<()> + Send + 'static) -> Self {
        Self(Some(Box::new(restore)))
    }

    /// Schedules restoration and waits briefly for the platform callback to finish.
    pub async fn restore(mut self) {
        if let Some(restore) = self.0.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), restore(false)).await;
        }
    }
}

impl Drop for KeyboardFocus {
    fn drop(&mut self) {
        if let Some(restore) = self.0.take() {
            drop(restore(true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyboardFocus, oneshot};

    #[tokio::test]
    async fn completion_waits_for_the_native_acknowledgement() {
        let (acknowledge, pending) = oneshot::channel();
        let (started, restoring) = oneshot::channel();
        let focus = KeyboardFocus::new(move |cancelled| {
            started.send(cancelled).unwrap();
            pending
        });
        let completed = tokio::spawn(focus.restore());
        assert!(!restoring.await.unwrap());
        assert!(!completed.is_finished());
        acknowledge.send(()).unwrap();
        completed.await.unwrap();
    }

    #[test]
    fn dropping_the_scope_schedules_cancellation_cleanup() {
        let (started, restoring) = oneshot::channel();
        let focus = KeyboardFocus::new(move |cancelled| {
            started.send(cancelled).unwrap();
            oneshot::channel().1
        });
        drop(focus);
        assert!(restoring.blocking_recv().unwrap());
    }
}
