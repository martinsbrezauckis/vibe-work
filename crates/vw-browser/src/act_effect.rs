//! The state of one agent act, which travels with the act (the same `Arc` as the native-input flag it extends): native
//! input was sent, or the act may already have had an effect. It lets a Stop that arrives before the answer say the
//! outcome is unknown instead of "Not run". Never a reply marker and never shared between acts.
use crate::act::Action;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// How an act can change something. `Action::effect` decides it for every kind with an exhaustive match, so a new
/// kind does not compile until someone decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// A pure wait or read: it changes nothing.
    Pure,
    /// A host control that `perform` runs itself; `perform` marks it before its handler.
    Host,
    /// The page's own act pipeline; its first step marks it (`perform_page`, `page_element_act`).
    Page,
}

/// `Deref` gives the native-input flag (native input was sent); `effect` says the act may already have had an effect.
/// `effect` is set right before the first step that can change something and is never reset: a new act starts with a
/// new state.
#[derive(Debug, Default)]
pub(crate) struct ActState {
    native: Arc<AtomicBool>,
    effect: AtomicBool,
}

impl Deref for ActState {
    type Target = AtomicBool;
    fn deref(&self) -> &AtomicBool {
        &self.native
    }
}

impl ActState {
    /// Shares the native-input flag with the preview engine that dispatches the input.
    pub(crate) fn native_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.native)
    }

    /// Marks the act when it can change something (a pure act never is).
    pub(crate) fn may_have_effect(&self, action: &Action) {
        if action.effect() != Effect::Pure {
            self.effect.store(true, Ordering::Release);
        }
    }

    /// Whether the act may already have had an effect.
    pub(crate) fn had_effect(&self) -> bool {
        self.effect.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The decision per kind. `Action::effect` has no wildcard arm, so a new kind fails to compile until it is decided
    /// there; these are the decisions that matter for a Stop.
    #[test]
    fn pure_waits_and_reads_are_pure_and_everything_that_can_change_something_is_not() {
        for (request, expected) in [
            (json!({"action":"wait","ms":100}), Effect::Pure),
            (json!({"action":"wait","selector":"button"}), Effect::Pure),
            (json!({"action":"click","ref":"e12345678"}), Effect::Page),
            (
                json!({"action":"navigate","url":"https://x.test/"}),
                Effect::Page,
            ),
            (
                json!({"action":"raw.execute","expression":"1"}),
                Effect::Host,
            ),
        ] {
            let action = crate::parse(&request).expect("a valid act");
            assert_eq!(action.effect(), expected, "{request}");
        }
    }

    #[test]
    fn native_dispatch_shares_the_act_flag() {
        let state = ActState::default();
        let dispatched = state.native_flag();
        dispatched.store(true, Ordering::Release);
        assert!(state.load(Ordering::Acquire));
        assert!(!state.had_effect());
    }

    /// A pure act never sets the state; any other act does, and nothing resets it.
    #[test]
    fn the_state_is_set_by_an_act_that_can_change_something_and_never_reset() {
        let state = ActState::default();
        let wait = crate::parse(&json!({"action":"wait","ms":100})).expect("a valid act");
        state.may_have_effect(&wait);
        assert!(!state.had_effect());
        let click =
            crate::parse(&json!({"action":"click","ref":"e12345678"})).expect("a valid act");
        state.may_have_effect(&click);
        state.may_have_effect(&wait);
        assert!(state.had_effect());
        assert!(
            !state.load(Ordering::Acquire),
            "native input is its own flag"
        );
    }
}
