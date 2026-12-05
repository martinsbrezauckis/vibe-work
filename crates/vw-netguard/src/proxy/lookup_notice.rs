//! One app-wide notice for an unanswered native proxy lookup. Retry only reruns the same checked lookup.
//! Used by the guard's system resolver and the main desktop webview; it never chooses a route or saves settings.

use super::{Error, lookup_routes, system_resolver};
use std::sync::{Mutex, PoisonError};
use url::Url;

/// The episode and hostname that the app can show. No URL, upstream proxy address or sign-in is exposed.
pub struct LookupNotice {
    /// A retry must name the current episode.
    pub id: u64,
    /// The hostname that the system was asked about.
    pub host: String,
}

#[derive(Default)]
struct State {
    generation: u64,
    target: Option<Url>,
}

impl State {
    fn notice(&self) -> Option<LookupNotice> {
        Some(LookupNotice {
            id: self.generation,
            host: self.target.as_ref()?.host_str()?.to_owned(),
        })
    }

    fn clear(&mut self) {
        self.target = None;
        self.generation = self.generation.wrapping_add(1);
    }

    fn observe(&mut self, generation: u64, target: Url, outcome: Result<(), Error>) {
        if self.generation != generation {
            return;
        }
        match outcome {
            Err(Error::Discovery) if self.target.is_none() => self.target = Some(target),
            Ok(()) if self.target.as_ref() == Some(&target) => self.clear(),
            _ => {}
        }
    }

    fn retry_target(&self, id: u64) -> Option<Url> {
        self.target
            .as_ref()
            .filter(|_| id == self.generation)
            .cloned()
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    generation: 1,
    target: None,
});
static RETRYING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn generation() -> u64 {
    state().generation
}

pub(super) fn observe(generation: u64, target: Url, outcome: Result<(), Error>) {
    state().observe(generation, target, outcome);
}

/// Read the nonblocking app notice, if a system lookup is waiting for recovery.
#[must_use]
pub fn current() -> Option<LookupNotice> {
    state().notice()
}

/// Called after an approved, applied network settings change.
pub fn settings_changed() {
    state().clear();
}

/// Retry one known lookup on the same bounded resolver workers as network requests.
/// A stale button and a second concurrent click do nothing. No request is resent.
pub async fn retry(id: u64) {
    let Ok(_retry) = RETRYING.try_lock() else {
        return;
    };
    let target = state().retry_target(id);
    if let Some(target) = target {
        let _ = lookup_routes(system_resolver().clone(), target, Some(id)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_failures_share_an_episode_and_only_its_destination_can_clear_it() {
        let mut state = State::default();
        let target = Url::parse("https://failed.test/path").expect("target");
        let other = Url::parse("https://other.test/").expect("other");
        state.observe(0, target.clone(), Err(Error::Discovery));
        let initial = state.notice().expect("notice");
        state.observe(0, target.clone(), Err(Error::Discovery));
        state.observe(0, other.clone(), Err(Error::Discovery));
        state.observe(0, other, Ok(()));
        let repeated = state.notice().expect("same notice");
        assert_eq!(initial.id, repeated.id);
        assert_eq!(repeated.host, "failed.test");
        assert_eq!(state.retry_target(initial.id), Some(target.clone()));
        state.observe(0, target.clone(), Ok(()));
        state.observe(0, target, Err(Error::Discovery));
        assert!(state.notice().is_none());
        assert!(state.retry_target(initial.id).is_none());
    }

    #[test]
    fn settings_change_fences_out_an_older_lookup_and_transport_refusal_does_not_notify() {
        let mut state = State::default();
        let target = Url::parse("https://failed.test/").expect("target");
        state.observe(0, target.clone(), Err(Error::Discovery));
        state.clear();
        state.observe(0, target.clone(), Err(Error::Discovery));
        state.observe(1, target, Err(Error::Refused));
        assert!(state.notice().is_none());
    }
}
