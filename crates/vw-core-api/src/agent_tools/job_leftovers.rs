//! Programs a `process_start` shell left running in its Job Object after the shell itself exited (Windows).
//!
//! The shell is a registered fact of the chat and was started in a job; once it has exited, what it started in the
//! background (`Start-Process server.exe; exit`) is no longer its descendant, but it is still in the job. The process
//! list and the Processes panel show these programs under the chat, and a Stop of one ends exactly that job.
//! Job membership is the only proof (`vw_procmon::left_in_jobs`): nothing is listed or stopped on a time window, a
//! pid or a start token, and elsewhere (no job) this lists nothing.
//!
//! Depends on: vw-procmon (registry inputs, snapshot), `launches`, `start` (`LABEL`). Called by: `process_lifecycle`
//! (`processes_list`, `process_stop`), `panel` (the Processes panel).
//! Invariants: read-only; only the session's own `process_start` shells count, never another chat's.

use serde_json::{Value, json};
use vw_platform::sync::LockRecover;
use vw_procmon::{LeftInJob, ProcessInfo, ProcessRef, Snapshot};

use super::AgentTools;
use super::session::{tree_listeners, url};
use super::start::LABEL;
use crate::core::Shared;

/// The live programs left in the jobs of the session's exited `process_start` shells.
pub(super) fn of(shared: &Shared, snapshot: &Snapshot, session_id: &str) -> Vec<LeftInJob> {
    let mut inputs = shared.procmon.inputs(&[]);
    inputs.own.retain(|p| p.label == LABEL);
    vw_procmon::left_in_jobs(snapshot, &inputs, session_id)
}

/// What `target` names for Stop: a registered shell names its held job even after it exits. A listed member names
/// that shell, so Stop uses the shell's registered job and session authority when the member has already exited.
/// Other processes name themselves.
///
/// # Errors
/// The text of the scan error: with the OS tables unreadable it cannot be told whether the shell left anything, and a
/// Stop must not then answer "stopped" for a gone shell.
pub(super) fn named_by(
    shared: &Shared,
    session_id: &str,
    target: ProcessRef,
) -> Result<ProcessRef, String> {
    let snapshot = shared.procmon.scan().map_err(|e| e.to_string())?;
    let mut inputs = shared.procmon.inputs(&[]);
    inputs
        .own
        .retain(|p| p.label == LABEL && p.session_id.as_deref() == Some(session_id));
    if let Some(job) = inputs.jobs.iter().find(|job| job.shell == target)
        && inputs.own.iter().any(|own| own.process == target)
    {
        job.job.members().ok_or_else(|| "Outcome unknown: the job members could not be checked; call processes_list before trying again.".to_owned())?;
        return Ok(target);
    }
    Ok(vw_procmon::left_in_jobs(&snapshot, &inputs, session_id)
        .into_iter()
        .find(|left| left.member == target)
        .map_or(target, |left| left.shell))
}

/// True when `shell` was started in a job that can be asked: what it left running is then known (listed, or nothing),
/// and a stop that names it ends it.
pub(super) fn has_job_proof(shared: &Shared, shell: ProcessRef) -> bool {
    shared
        .procmon
        .inputs(&[])
        .jobs
        .iter()
        .any(|j| j.shell == shell && j.job.members().is_some())
}

/// Whether the exact shell still has a registered Job Object. Membership is checked separately so an unreadable
/// query remains an unknown Stop outcome instead of taking the exited-PID path.
pub(super) fn has_registered_job(shared: &Shared, shell: ProcessRef) -> bool {
    shared
        .procmon
        .inputs(&[])
        .jobs
        .iter()
        .any(|j| j.shell == shell)
}

/// A registered job still has members, or its membership is unreadable. Neither case permits a listing scan to
/// discard the held job and the shell's approved launch; an unreadable job must remain unknown for Stop/restart.
pub(super) fn may_have_members(shared: &Shared, shell: ProcessRef) -> bool {
    shared.procmon.inputs(&[]).jobs.iter().any(|entry| {
        entry.shell == shell
            && !entry
                .job
                .members()
                .is_some_and(|members| members.is_empty())
    })
}

/// The command the exited shell was started with, as the agent wrote it.
pub(super) fn command(tools: &AgentTools, shell: ProcessRef) -> Option<String> {
    tools.launches.of(shell).map(|l| l.command).or_else(|| {
        tools
            .finished
            .lock_or_recover()
            .iter()
            .find(|s| s.process == shell)
            .map(|s| s.command.clone())
    })
}

/// One program of `processes_list`'s answer.
pub(super) fn entry(tools: &AgentTools, snapshot: &Snapshot, left: &LeftInJob) -> Value {
    let listening = tree_listeners(snapshot, left.member);
    json!({
        "pid": left.member.pid,
        "name": snapshot.processes.get(&left.member.pid).and_then(ProcessInfo::exe_name),
        "status": "still running after the shell that started it exited",
        "command": command(tools, left.shell),
        "shellPid": left.shell.pid,
        "listening": listening.iter().map(|(_, p)| *p).collect::<Vec<_>>(),
        "urls": listening.iter().map(|(a, p)| url(*a, *p)).collect::<Vec<_>>(),
    })
}
