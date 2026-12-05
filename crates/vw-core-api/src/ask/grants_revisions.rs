//! Monotonic source revisions, kept under the same lock as session grants.
use super::{Context, Grants, Kept, Revision, RuleSnapshot};
use crate::ask::tool_calls::explicit_rules::{SettingsRules, Source};
use std::collections::{BTreeMap, BTreeSet};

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
        self.advance(revisions, |_| {})
    }

    pub(crate) fn rule_contexts(&self) -> BTreeSet<(String, Context)> {
        self.lock()
            .kept
            .iter()
            .filter_map(|kept| {
                let rule = kept.person_rule.as_ref()?;
                Some((kept.owner.clone(), rule.context.clone()))
            })
            .collect()
    }

    /// Settings may carry an existing grant across one checked home-config write.
    pub(crate) fn advance_settings_revisions(
        &self,
        revisions: &[Revision],
        before: &SettingsRules,
        after: &SettingsRules,
        contexts: &BTreeSet<(String, Context)>,
    ) -> bool {
        self.advance(revisions, |kept| {
            let Some(snapshot) = kept.person_rule.as_mut() else {
                return;
            };
            if !snapshot.revisions.contains(&before.binding)
                || !contexts.contains(&(kept.owner.clone(), snapshot.context.clone()))
                || !snapshot
                    .keys
                    .as_ref()
                    .is_some_and(|keys| before.governs_the_same_tools(after, keys))
            {
                return;
            }
            if let Some(file) = snapshot.revisions.iter_mut().find(|r| **r == before.file) {
                *file = after.file.clone();
            }
        })
    }

    fn advance(&self, revisions: &[Revision], mut update: impl FnMut(&mut Kept)) -> bool {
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
        kept.retain_mut(|kept| {
            update(kept);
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
