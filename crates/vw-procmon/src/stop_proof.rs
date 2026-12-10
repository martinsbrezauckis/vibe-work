//! Live process proof used while signalling an ordinary Stop.

use super::{Authority, Plan, StopError, authorize};
use crate::attribution::{Attribution, Inputs};
use crate::os;
use crate::registry::OwnProcessRegistry;
use crate::signal;
use crate::types::{ProcessInfo, ProcessRef, Snapshot};

/// What a stop knows to judge a handle it holds: the plan, the registry and the authority it runs on.
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix signal path asks for proof")
)]
pub(super) struct StopProof<'a> {
    pub(super) plan: &'a Plan,
    pub(super) inputs: &'a Inputs,
    pub(super) registry: Option<&'a OwnProcessRegistry>,
    pub(super) authority: &'a Authority,
    pub(super) exact_session: Option<&'a str>,
}

impl signal::Proof for StopProof<'_> {
    fn confirm(&mut self, held: &[ProcessRef]) -> Result<Vec<ProcessRef>, StopError> {
        Ok(confirmed(&os::snapshot()?, self, held))
    }

    fn newly_proven(&mut self, signalled: &[ProcessRef]) -> Result<Vec<ProcessRef>, StopError> {
        let snapshot = os::snapshot()?;
        let trusted = self
            .registry
            .map(|registry| protected_inputs(self.inputs, registry, self.authority));
        Ok(proven_now(
            &snapshot,
            self.plan,
            signalled,
            trusted.as_ref().unwrap_or(self.inputs),
            self.authority,
        ))
    }
}

/// A session or ledger stop may use only roots whose registration-time handle is still live. Reattached records
/// cannot prove identity across a restart. User-confirmed stops retain their existing attribution inputs.
pub(super) fn protected_inputs(
    inputs: &Inputs,
    registry: &OwnProcessRegistry,
    authority: &Authority,
) -> Inputs {
    let mut trusted = inputs.clone();
    // RR4-2 residual: User Stop can retain a restored or just-exited same-PID, same-tick fact.
    if cfg!(unix) && matches!(authority, Authority::Session(_) | Authority::Ledger) {
        let facts = registry.stop_facts();
        trusted.own.retain(|entry| facts.contains(entry));
        trusted.adopted.clear();
    }
    trusted
}

/// Of `held` (handles already open), the processes that `snapshot`, taken after they were opened, still proves: the
/// same process (pid, start token, same user, not this app), in the planned group, and the caller's by independent
/// provenance. The target must pass the checks `stop_inner` made before planning (the authority, and the exact
/// registration for a receipt-backed stop); another member is a descendant of the verified target (which is held and
/// not yet signalled, so it is alive and its pid is its own) or passes the same authority check as at planning. With
/// no target among `held` (the later pass) only the authority check remains. A process that was signalled earlier is
/// never an ancestor here: its pid may be another process by now. A pid and start token that match an earlier
/// snapshot are never enough: the process behind a newly opened handle may be another one that reused them.
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix signal path asks for proof")
)]
pub(super) fn confirmed(
    snapshot: &Snapshot,
    proof: &StopProof<'_>,
    held: &[ProcessRef],
) -> Vec<ProcessRef> {
    let StopProof {
        plan,
        inputs,
        registry,
        authority,
        exact_session,
    } = proof;
    let trusted = registry.map(|registry| protected_inputs(inputs, registry, authority));
    let inputs = trusted.as_ref().unwrap_or(inputs);
    let mut attribution = Attribution::new(snapshot, inputs);
    let live = |process: ProcessRef| {
        snapshot.alive(process.pid).filter(|info| {
            info.start == Some(process.start)
                && info.same_user == Some(true)
                && !snapshot.is_self_or_ancestor(process.pid)
        })
    };
    let target_proven = held.contains(&plan.target)
        && live(plan.target).is_some_and(|info| {
            plan.group.is_none_or(|group| info.pgid == Some(group))
                && exact_session.is_none_or(|session| {
                    inputs.own.iter().any(|entry| {
                        entry.process == plan.target && entry.session_id.as_deref() == Some(session)
                    })
                })
                && authorize(
                    plan.target.pid,
                    &attribution.process(plan.target.pid),
                    authority,
                )
                .is_ok()
        });
    let anchor = target_proven.then_some(plan.target);
    held.iter()
        .copied()
        .filter(|process| {
            let Some(info) = live(*process) else {
                return false;
            };
            if *process == plan.target {
                return target_proven;
            }
            plan.group.is_some_and(|group| info.pgid == Some(group))
                && (anchor.is_some_and(|anchor| snapshot.descends_from(process.pid, anchor))
                    || (!matches!(authority, Authority::Ledger)
                        && authorize(process.pid, &attribution.process(process.pid), authority)
                            .is_ok()))
        })
        .collect()
}

/// The live members of the planned group in `snapshot` that were not signalled yet and that the caller owns on their
/// own current provenance: the same authority check as at planning (a fact for a session; the ledger adds none).
/// Descent from a process that was signalled earlier is NOT accepted here: that process may have exited and been
/// reaped, and its pid and start token may now belong to an unrelated process whose children would then look like
/// the caller's. A program in the group that is not proven this way is left running, never an error.
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix signal path asks for proof")
)]
pub(super) fn proven_now(
    snapshot: &Snapshot,
    plan: &Plan,
    signalled: &[ProcessRef],
    inputs: &Inputs,
    authority: &Authority,
) -> Vec<ProcessRef> {
    let Some(group) = plan.group else {
        return Vec::new();
    };
    if matches!(authority, Authority::Ledger) {
        return Vec::new();
    }
    let mut attribution = Attribution::new(snapshot, inputs);
    snapshot
        .processes
        .values()
        .filter(|p| {
            p.alive
                && p.pgid == Some(group)
                && p.same_user == Some(true)
                && !snapshot.is_self_or_ancestor(p.pid)
        })
        .filter_map(ProcessInfo::reference)
        .filter(|reference| !signalled.contains(reference))
        .filter(|reference| {
            authorize(
                reference.pid,
                &attribution.process(reference.pid),
                authority,
            )
            .is_ok()
        })
        .collect()
}
