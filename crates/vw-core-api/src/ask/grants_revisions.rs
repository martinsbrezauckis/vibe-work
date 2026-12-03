//! Monotonic source revisions, kept under the same lock as session grants.
use super::{Grants, Revision, RuleSnapshot};
use crate::ask::tool_calls::explicit_rules::Source;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Revisions {
    current: BTreeMap<Source, u64>,
}

impl Revisions {
    pub(super) fn current(&self, snapshot: &RuleSnapshot) -> bool {
        !snapshot.revisions.is_empty()
            && snapshot.revisions.iter().all(|revision| {
                self.current.get(&revision.source).copied().unwrap_or(0) <= revision.number
            })
    }
}

impl Grants {
    /// Publish observed revisions and revoke every older admission in one grant-store operation.
    pub(crate) fn advance_revisions(&self, revisions: &[Revision]) -> bool {
        let mut state = self.lock();
        let mut changed = false;
        for revision in revisions {
            let current = state
                .revisions
                .current
                .entry(revision.source.clone())
                .or_default();
            if revision.number > *current {
                *current = revision.number;
                changed = true;
            }
        }
        if !changed {
            return false;
        }
        let before = state.kept.len();
        let super::State {
            kept, revisions, ..
        } = &mut *state;
        kept.retain(|kept| {
            let valid = kept
                .person_rule
                .as_ref()
                .is_some_and(|snapshot| revisions.current(snapshot));
            if !valid {
                kept.admission.revoke();
            }
            valid
        });
        kept.len() != before
    }
}
