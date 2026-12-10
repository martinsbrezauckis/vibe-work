//! Stopping a process that is in the Job Object of a registered agent shell (Windows): the whole job ends, through
//! the job, and nothing outside it.
//!
//! A stop of the shell, or of anything it left running, names the job (`attribution`: a member is a fact of the
//! shell's session). The stop then ends exactly that job in one call, so nothing in it can start another process
//! first, and it cannot touch a process that merely reused a pid: the job only ever holds its own members.
//! Authority is the attribution's: another chat's member is refused before this runs (`NotThisSession`).
//!
//! Depends on: `attribution`, `jobs`, `stop` (`Plan`, config, errors), `os`. Called by: `stop` (`stop_inner`).
//! Invariants:
//! - The job is ended through its handle, never by a pid or a group id; no time window and no pid or start token
//!   equality decides what is ended. Only what the job holds when it is ended can end, so a stop that comes after
//!   the last member exited, or names a pid that was reused, ends nothing that is not the chat's.
//! - Every process the job holds must be the same user's and not this app or an ancestor, or nothing is ended: the
//!   job is ended whole, so one member that is not ours would be ended with it.
//! - The members named in the outcome are the ones this scan shows as members; the job's end does not wait for them.

use std::time::Instant;

use crate::attribution::Attribution;
use crate::jobs::JobRef;
use crate::stop::{Plan, StopConfig, StopError, StopRefusal};
use crate::types::{ProcessRef, Snapshot};

/// The plan to end the whole job that holds `target`, when `target` is in the job of a registered agent shell.
///
/// # Errors
/// [`StopRefusal::GroupShared`] when the job holds a process that is not the same user's or is this app or an ancestor
/// of it (ending the job would end it).
pub(crate) fn plan(
    snapshot: &Snapshot,
    target: ProcessRef,
    attribution: &mut Attribution<'_>,
) -> Result<Option<(Plan, JobRef)>, StopRefusal> {
    let Some(live) = attribution.job_holding(target.pid) else {
        return Ok(None);
    };
    let (job, shell, pids) = (live.job.clone(), live.own.process, live.pids.clone());
    let mut members = vec![target];
    for member in pids.into_iter().filter(|pid| *pid != target.pid) {
        let Some(info) = snapshot.alive(member) else {
            continue;
        };
        if info.same_user != Some(true) || snapshot.is_self_or_ancestor(member) {
            return Err(StopRefusal::GroupShared {
                pid: target.pid,
                member,
                owner: attribution.process(member).owner,
            });
        }
        // A process this scan shows as older than the shell is a stale pid, not a member: it is not named.
        if let Some(reference) = info
            .reference()
            .filter(|reference| reference.start >= shell.start)
        {
            members.push(reference);
        }
    }
    let names = members
        .iter()
        .filter_map(|m| {
            snapshot
                .processes
                .get(&m.pid)
                .map(|p| (m.pid, p.name.clone()))
        })
        .collect();
    let plan = Plan {
        group: None,
        members,
        target,
        names,
    };
    Ok(Some((plan, job)))
}

/// A registered shell names its held job even after the shell or a previously selected member exits.
/// A member missing from this scan or an unreadable job is unknown, so neither can authorize whole-job termination.
pub(crate) fn registered_plan(
    snapshot: &Snapshot,
    shell: ProcessRef,
    job: &JobRef,
) -> Result<Option<Plan>, StopError> {
    let pids = job.members().ok_or_else(|| StopError::Signal {
        pid: shell.pid,
        reason: "the job members could not be checked".to_owned(),
    })?;
    if pids.is_empty() {
        return Ok(None);
    }
    let mut members = Vec::new();
    let mut names = Vec::new();
    for pid in pids {
        let Some(info) = snapshot.alive(pid) else {
            return Err(StopError::Signal {
                pid: shell.pid,
                reason: "a job member could not be checked".to_owned(),
            });
        };
        if info.same_user != Some(true)
            || snapshot.is_self_or_ancestor(pid)
            || info.start.is_none_or(|start| start < shell.start)
        {
            return Err(StopRefusal::GroupShared {
                pid: shell.pid,
                member: pid,
                owner: crate::attribution::Owner::OtherApp {
                    name: info.exe_name(),
                    candidates: Vec::new(),
                },
            }
            .into());
        }
        let Some(reference) = info.reference() else {
            return Err(StopError::Signal {
                pid: shell.pid,
                reason: "a job member has no process identity".to_owned(),
            });
        };
        members.push(reference);
        names.push((pid, info.name.clone()));
    }
    Ok(Some(Plan {
        group: None,
        members,
        target: shell,
        names: names.into_iter().collect(),
    }))
}

/// Ends the job, then waits up to the kill grace for its named members, and anything else the job still holds, to be
/// gone. Returns what the signal step of a stop returns: (delivered, escalated, pids still running).
///
/// # Errors
/// [`StopError::Signal`] when the job could not be ended (nothing was ended).
pub(crate) fn end(
    plan: &Plan,
    job: &JobRef,
    config: &StopConfig,
) -> Result<(bool, bool, Vec<u32>), StopError> {
    job.terminate().map_err(|error| StopError::Signal {
        pid: plan.target.pid,
        reason: format!("the job could not be ended: {error}"),
    })?;
    let deadline = Instant::now() + config.kill_grace;
    loop {
        let mut alive = plan.alive_members();
        // What the job itself still holds counts too, a member the scan did not show among them: the stop is not
        // reported done while the job holds a process.
        let current = job.members().ok_or_else(|| StopError::Signal {
            pid: plan.target.pid,
            reason: "the job members could not be checked after termination".to_owned(),
        })?;
        for pid in current {
            if !alive.contains(&pid) {
                alive.push(pid);
            }
        }
        if alive.is_empty() || Instant::now() >= deadline {
            return Ok((true, false, alive));
        }
        std::thread::sleep(config.poll);
    }
}

#[cfg(test)]
#[path = "job_stop_tests.rs"]
mod tests;
