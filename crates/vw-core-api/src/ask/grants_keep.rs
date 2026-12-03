//! Publish a claimed grant only while its lifetime and rule snapshot are current.
use super::{
    Admission, AdmissionState, AnsweredBy, Arc, AtomicBool, Grants, KeepFailure, Kept, Ordering,
    Pending, Scopeable, SessionGrant,
};

impl Grants {
    /// Keeps a candidate in tests, including fixtures that omit a rule snapshot.
    #[cfg(test)]
    pub(crate) fn keep(&self, pending: Pending, by: AnsweredBy, now: u64) -> Option<SessionGrant> {
        self.keep_checked(pending, by, now, false).ok()
    }

    pub(crate) fn keep_for_answer(
        &self,
        pending: Pending,
        by: AnsweredBy,
        now: u64,
    ) -> Result<SessionGrant, KeepFailure> {
        self.keep_checked(pending, by, now, true)
    }

    fn keep_checked(
        &self,
        pending: Pending,
        by: AnsweredBy,
        now: u64,
        require_rule: bool,
    ) -> Result<SessionGrant, KeepFailure> {
        let mut state = self.lock();
        if !pending.session_lifetime.load(Ordering::SeqCst)
            || !pending.owner_lifetime.load(Ordering::SeqCst)
        {
            return Err(KeepFailure::ChatEnded);
        }
        if require_rule && !pending.has_person_rule() {
            return Err(KeepFailure::SettingsUnreadable);
        }
        if pending
            .person_rule
            .as_ref()
            .is_some_and(|sample| !state.revisions.current(sample))
        {
            return Err(KeepFailure::Changed);
        }
        let Scopeable::Grant {
            tool,
            permissions,
            labels,
            covers,
        } = pending.scope
        else {
            return Err(KeepFailure::Changed);
        };
        if let Some(kept) = state.kept.iter_mut().find(|k| {
            k.grant.session == pending.session
                && k.grant.tool == tool
                && k.grant.permissions == permissions
        }) {
            kept.person_rule = pending.person_rule;
            return Ok(kept.grant.clone());
        }
        state.next += 1;
        let grant = SessionGrant {
            id: format!("grant-{}", state.next),
            session: pending.session,
            tool,
            every_call: permissions.is_empty(),
            permissions,
            labels,
            created_at: now,
            by,
            covers,
            uses: 0,
            last_used_at: None,
        };
        state.kept.push(Kept {
            grant: grant.clone(),
            person_rule: pending.person_rule,
            owner: pending.owner,
            admission: Admission(Arc::new(AdmissionState {
                allowed: AtomicBool::new(true),
                dispatch: tokio::sync::Mutex::new(()),
            })),
        });
        Ok(grant)
    }
}
