//! Process observation, retained output, stop and restart for the credential's chat.
//! Called by the tool dispatcher and session cleanup; uses the existing monitor authority and launch records.
//! Ownership checks and output retention order remain in the same functions.
use crate::agent_tools::exited_stop;
use crate::agent_tools::job_leftovers;
use crate::agent_tools::launches::Launch;
use crate::agent_tools::session::{alive, refusal_text, tree_listeners, url};
use crate::agent_tools::start::{
    BACKGROUND_MAY_RUN, LABEL, OLD_PROCESS_STOPPED, StartRequest, process_start,
};
use crate::agent_tools::{AgentTools, FinishedHere, StartedHere};
use crate::core::Shared;
use serde_json::{Value, json};
use vw_agent_tools::output;
use vw_platform::sync::LockRecover;
use vw_procmon::{Attribution, ProcessClass, ProcessRef, StopError};

pub(super) fn pid_arg(args: &Value) -> Result<u32, String> {
    args.get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 1 && i32::try_from(*p).is_ok())
        .ok_or_else(|| "pid must be a process id from processes_list".to_owned())
}

/// The identity of `pid` as this session knows it (registered, re-attached or launched), else the OS's now.
pub(super) fn known_ref(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    pid: u32,
) -> Option<ProcessRef> {
    if let Some(current) = current_live_launch_ref(shared, tools, session_id, pid) {
        return Some(current);
    }
    let registered = shared
        .procmon
        .registry()
        .for_session(session_id)
        .into_iter()
        .map(|p| p.process);
    let launched = tools
        .launches
        .all()
        .into_iter()
        .filter(|l| l.session_id == session_id)
        .map(|l| l.process);
    let adopted = shared
        .procmon
        .inputs(&[])
        .adopted
        .into_iter()
        .filter(|a| a.session_id == session_id)
        .map(|a| a.process);
    registered
        .chain(launched)
        .chain(adopted)
        .find(|r| r.pid == pid)
        .or_else(|| vw_procmon::identity(pid))
}

/// A live launch of this chat, preferring one whose original registration grants Stop authority.
fn current_live_launch_ref(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    pid: u32,
) -> Option<ProcessRef> {
    let facts = shared.procmon.registry().stop_facts();
    let live: Vec<_> = tools
        .launches
        .all()
        .into_iter()
        .filter(|launch| launch.session_id == session_id && launch.process.pid == pid)
        .map(|launch| launch.process)
        .filter(|process| vw_procmon::is_alive(*process))
        .collect();
    live.iter()
        .copied()
        .find(|process| {
            facts.iter().any(|entry| {
                entry.session_id.as_deref() == Some(session_id) && entry.process == *process
            })
        })
        .or_else(|| live.into_iter().next())
}

pub(super) fn processes_list(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
) -> Result<Value, String> {
    // The lease is topped up here too, so the agent sees its ports before its first start:
    // an empty list made the model guess).
    let _ = shared.procmon.lease(session_id);
    let snapshot = shared.procmon.scan().map_err(|e| e.to_string())?;
    snapshot_exited(shared, tools, session_id);
    let sessions = crate::processes::contexts(&shared.store);
    let inputs = shared.procmon.inputs(&sessions);
    let mut ours: Vec<(ProcessRef, bool)> = shared
        .procmon
        .registry()
        .for_session(session_id)
        .into_iter()
        .filter(|p| p.label == LABEL)
        .map(|p| (p.process, false))
        .collect();
    for adopted in inputs.adopted.iter().filter(|a| a.session_id == session_id) {
        if !ours.iter().any(|(r, _)| *r == adopted.process) {
            ours.push((adopted.process, true));
        }
    }
    let mut processes = Vec::new();
    let mut covered: Vec<ProcessRef> = Vec::new();
    // Windows: what an exited shell left running in its job stays this chat's; its record stays while that runs.
    let left = job_leftovers::of(shared, &snapshot, session_id);
    for (process, earlier) in ours {
        let earlier = earlier || !tools.started.lock_or_recover().contains_key(&process);
        let launch = tools.launches.of(process);
        if ended(&snapshot, process) {
            if !job_leftovers::may_have_members(shared, process) {
                shared.procmon.registry().unregister_process(process);
                finish_launch(tools, process, "exited");
            }
            continue;
        }
        covered.push(process);
        if let Some(launch) = &launch {
            let _ = output::enforce_cap(&launch.log, output::LOG_CAP);
        }
        let listening = tree_listeners(&snapshot, process);
        // The name of what listens (the server), else of the started process (often the shell).
        let named = snapshot
            .listeners
            .iter()
            .filter(|l| listening.iter().any(|(_, p)| *p == l.port))
            .find_map(|l| l.pid)
            .unwrap_or(process.pid);
        processes.push(json!({
            "pid": process.pid,
            "name": snapshot.processes.get(&named).and_then(vw_procmon::ProcessInfo::exe_name),
            "status": if earlier { "started earlier, still running" } else { "running" },
            "command": launch.as_ref().map(|l| l.command.clone()),
            "cwd": launch.as_ref().map(|l| l.cwd.display().to_string()),
            "port": launch.as_ref().and_then(|l| l.port),
            "shell": launch.as_ref().and_then(|l| l.shell.clone()),
            "listening": listening.iter().map(|(_, p)| *p).collect::<Vec<_>>(),
            "urls": listening.iter().map(|(a, p)| url(*a, *p)).collect::<Vec<_>>(),
        }));
    }
    snapshot_adopted(shared, tools, session_id, &snapshot);
    covered.extend(left.iter().map(|l| l.member));
    processes.extend(
        left.iter()
            .map(|l| job_leftovers::entry(tools, &snapshot, l)),
    );
    processes.extend(finished_here(tools, session_id));
    let mut attribution = Attribution::new(&snapshot, &inputs);
    let other_listeners: Vec<Value> = attribution
        .listeners()
        .into_iter()
        .filter(|l| l.attributed.owner.session() == Some(session_id))
        .filter(|l| {
            !l.listener.pid.is_some_and(|pid| {
                covered
                    .iter()
                    .any(|r| r.pid == pid || snapshot.descends_from(pid, *r))
            })
        })
        .map(|l| {
            json!({
                "pid": l.listener.pid,
                "name": l.listener.pid.and_then(|p| snapshot.processes.get(&p)).and_then(vw_procmon::ProcessInfo::exe_name),
                "port": l.listener.port,
                "url": url(l.listener.address, l.listener.port),
                "startedBy": if l.attributed.provenance == Some(ProcessClass::Agent) { "the agent outside process_start" } else { "unknown (found in this chat's folder)" },
            })
        })
        .collect();
    let background: Vec<Value> = sessions
        .iter()
        .filter(|s| s.session_id == session_id)
        .flat_map(|s| s.background.iter())
        .map(|b| json!({"processId": b.process_id, "status": b.status, "command": b.command}))
        .collect();
    Ok(json!({
        "processes": processes,
        "otherListeners": other_listeners,
        "vibeBackgroundProcesses": background,
        "leasedPorts": shared.procmon.leases().of(session_id),
    }))
}

/// A reattached launch can disappear without an in-memory start record or a registry row.
pub(super) fn snapshot_adopted(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    snapshot: &vw_procmon::Snapshot,
) {
    for launch in tools
        .launches
        .all()
        .into_iter()
        .filter(|l| l.session_id == session_id)
    {
        if ended(snapshot, launch.process)
            && !job_leftovers::may_have_members(shared, launch.process)
        {
            finish_launch(tools, launch.process, "exited");
        }
    }
}

/// A launch may have been registered after the scan; confirm death before deleting its log.
pub(super) fn ended(snapshot: &vw_procmon::Snapshot, process: ProcessRef) -> bool {
    !alive(snapshot, process) && !vw_procmon::is_alive(process)
}

/// Snapshot this run's natural exits before launch cleanup removes their logs.
pub(super) fn snapshot_exited(shared: &Shared, tools: &AgentTools, session_id: &str) {
    let mut started = tools.started.lock_or_recover();
    let mut exited: Vec<ProcessRef> = started
        .iter()
        .filter(|(_, s)| s.session_id == session_id && s.started.exited().is_some())
        .map(|(r, _)| *r)
        .collect();
    exited.sort_by_key(|process| {
        tools
            .launches
            .of(*process)
            .map_or(0, |launch| launch.started_ms)
    });
    for process in exited {
        if let Some(entry) = started.remove(&process) {
            let held_job = job_leftovers::has_registered_job(shared, process);
            if !held_job {
                shared.procmon.registry().unregister_process(process);
            }
            let code = entry.started.exited().flatten();
            retain_finished(
                tools,
                process,
                &entry,
                code.map_or_else(
                    || "exited (signal)".to_owned(),
                    |c| format!("exited (code {c})"),
                ),
            );
            if !held_job {
                tools.launches.remove(process);
            }
        }
    }
}

/// Finished `process_start` processes, newest 8 per session.
pub(super) fn finished_here(tools: &AgentTools, session_id: &str) -> Vec<Value> {
    tools
        .finished
        .lock_or_recover()
        .iter()
        .rev()
        .filter(|s| s.session_id == session_id)
        .take(8)
        .map(|s| {
            json!({
                "pid": s.process.pid,
                "status": s.status,
                "command": s.command,
                "shell": s.shell,
                "lastOutput": vw_terminal::strip_ansi(&s.last_output),
            })
        })
        .collect()
}

pub(super) fn retain_finished(
    tools: &AgentTools,
    process: ProcessRef,
    entry: &StartedHere,
    status: String,
) {
    let last_output = output::tail(&entry.log, 1024).unwrap_or_default();
    let mut finished = tools.finished.lock_or_recover();
    remember_finished(
        &mut finished,
        FinishedHere {
            session_id: entry.session_id.clone(),
            process,
            status,
            // The active launch keeps the full command; a finished snapshot has a fixed cap.
            command: entry.command.chars().take(16_384).collect(),
            shell: entry.started.shell.to_owned(),
            last_output,
        },
    );
}

pub(super) fn retain_launch(tools: &AgentTools, launch: &Launch, status: String) {
    let mut finished = tools.finished.lock_or_recover();
    remember_finished(
        &mut finished,
        FinishedHere {
            session_id: launch.session_id.clone(),
            process: launch.process,
            status,
            command: launch.command.chars().take(16_384).collect(),
            shell: launch.shell.clone().unwrap_or_default(),
            last_output: output::tail(&launch.log, 1024).unwrap_or_default(),
        },
    );
}

/// Serialize output capture and log removal with this run's reaper snapshots.
pub(super) fn finish_launch(tools: &AgentTools, process: ProcessRef, status: &str) {
    let mut started = tools.started.lock_or_recover();
    if let Some(entry) = started.remove(&process) {
        retain_finished(tools, process, &entry, status.to_owned());
    } else if let Some(launch) = tools.launches.of(process) {
        retain_launch(tools, &launch, status.to_owned());
    }
    tools.launches.remove(process);
}

pub(super) fn remember_finished(
    finished: &mut std::collections::VecDeque<FinishedHere>,
    entry: FinishedHere,
) {
    // A scan can observe death before the reaper, or two scans can copy the same launch.
    // The first snapshot owns the output; later readers may see its already-deleted log.
    if finished.iter().any(|s| s.process == entry.process) {
        return;
    }
    finished.push_back(entry);
    trim_finished(finished);
}

pub(in crate::agent_tools) fn trim_finished(
    finished: &mut std::collections::VecDeque<FinishedHere>,
) {
    // Walk backward so a hand-off that merges two sessions also keeps only their newest eight.
    let mut counts = std::collections::HashMap::<String, usize>::new();
    let mut retained = std::collections::VecDeque::new();
    while let Some(entry) = finished.pop_back() {
        let count = counts.entry(entry.session_id.clone()).or_default();
        if *count < 8 {
            retained.push_front(entry);
            *count += 1;
        }
    }
    *finished = retained;
    while finished.len() > 64 {
        finished.pop_front();
    }
}

pub(in crate::agent_tools) fn forget_finished(
    finished: &mut std::collections::VecDeque<FinishedHere>,
    session_id: &str,
) {
    finished.retain(|s| s.session_id != session_id);
}

pub(in crate::agent_tools) fn handoff_finished(
    finished: &mut std::collections::VecDeque<FinishedHere>,
    old: &str,
    new: &str,
) {
    for entry in finished.iter_mut().filter(|s| s.session_id == old) {
        new.clone_into(&mut entry.session_id);
    }
    trim_finished(finished);
}

pub(super) fn process_stop(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    args: &Value,
) -> Result<Value, String> {
    let pid = pid_arg(args)?;
    let current = current_live_launch_ref(shared, tools, session_id, pid);
    let target = current
        .or_else(|| known_ref(shared, tools, session_id, pid))
        .or_else(|| finished_ref(tools, session_id, pid))
        .ok_or_else(|| format!("pid {pid} is not running"))?;
    // A registered shell's held job survives its PID. Preserve that handle and session authority before the
    // finished-PID path refuses a numeric signal; a listed member names the same registered shell.
    let target = job_leftovers::named_by(shared, session_id, target)?;
    if job_leftovers::has_registered_job(shared, target) {
        return stop(shared, tools, session_id, target);
    }
    if let Some(finished) = finished_ref(tools, session_id, pid)
        && current.is_none()
        && !tools.started.lock_or_recover().contains_key(&finished)
        && tools.launches.of(finished).is_none()
    {
        return Ok(exited_stop::reply(
            finished,
            shared.procmon.scan().ok().as_deref(),
        ));
    }
    let reaped = tools
        .started
        .lock_or_recover()
        .get(&target)
        .is_some_and(|entry| entry.started.exited().is_some());
    if reaped || !vw_procmon::is_alive(target) {
        // A non-job shell has exited: nothing is signalled on a stale process identity.
        finish_launch(tools, target, "exited");
        return Ok(exited_stop::reply(
            target,
            shared.procmon.scan().ok().as_deref(),
        ));
    }
    stop(shared, tools, session_id, target)
}

/// A process this chat started in this run that has finished (its record is kept for the newest eight).
fn finished_ref(tools: &AgentTools, session_id: &str, pid: u32) -> Option<ProcessRef> {
    tools
        .finished
        .lock_or_recover()
        .iter()
        .find(|s| s.session_id == session_id && s.process.pid == pid)
        .map(|s| s.process)
}

/// The stop answer. When something is still running the reply says so in a plain sentence, so it cannot be read
/// as a finished stop: the named process itself, or only others of its process group (the list is the group, so
/// not every one of them was started by the named process). `alsoStopped` never lists a process that still runs.
/// For the stop a restart needs first (`restart`), the sentence also says that nothing new was started.
fn stop_reply(target: ProcessRef, outcome: &vw_procmon::StopOutcome, restart: bool) -> Value {
    let mut reply = json!({
        "pid": target.pid,
        "stopped": outcome.gone,
        "alsoStopped": outcome
            .members
            .iter()
            .filter(|p| **p != target.pid && !outcome.remaining.contains(p))
            .collect::<Vec<_>>(),
        // These are pre-stop listeners, not evidence that the ports are now free.
        "freedPorts": [],
        "stillRunning": outcome.remaining,
    });
    let nothing_new = if restart {
        " Nothing new was started."
    } else {
        ""
    };
    if outcome.remaining.contains(&target.pid) {
        reply["Outcome"] = json!(format!(
            "Process {} did not stop and is still running.{nothing_new} Call processes_list to check it, then try process_stop again or tell the user.",
            target.pid
        ));
    } else if !outcome.gone && !outcome.remaining.is_empty() {
        let pids = outcome
            .remaining
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let (count, who) = match outcome.remaining.len() {
            1 => (
                "1 other process".to_owned(),
                format!("is still running (pid {pids})"),
            ),
            n => (
                format!("{n} other processes"),
                format!("are still running (pids {pids})"),
            ),
        };
        reply["Outcome"] = json!(format!(
            "Process {} is no longer running, but {count} in its group {who}.{nothing_new} Call processes_list to check, then stop with process_stop or tell the user.",
            target.pid
        ));
    }
    reply
}

pub(super) fn stop(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    target: ProcessRef,
) -> Result<Value, String> {
    stop_for(shared, tools, session_id, target, false)
}

fn stop_for(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    target: ProcessRef,
    restart: bool,
) -> Result<Value, String> {
    let sessions = crate::processes::contexts(&shared.store);
    match shared.procmon.stop(session_id, target, &sessions) {
        Ok(outcome) => {
            if outcome.gone {
                finish_launch(tools, target, "stopped");
            }
            let mut reply = stop_reply(target, &outcome, restart);
            // A fresh scan is required: the pre-stop list can include listeners that survived or were rebound.
            // If the scan fails, leave the list empty rather than claim an unverified release.
            if let Ok(after) = shared.procmon.scan() {
                reply["freedPorts"] = json!(
                    outcome
                        .ports
                        .iter()
                        .filter(|port| !after
                            .listeners
                            .iter()
                            .any(|listener| listener.port == **port))
                        .collect::<Vec<_>>()
                );
            }
            Ok(reply)
        }
        Err(StopError::Refused(refusal)) => Err(crate::guard_refusals::record(
            shared,
            session_id,
            crate::GuardKind::Process,
            crate::guard_refusals::step(shared, session_id, None),
            &refusal_text(shared, &refusal),
        )),
        Err(other) => Err(format!(
            "Outcome unknown: the stop failed: {other}. Signals may have been sent; call processes_list before trying again."
        )),
    }
}

pub(crate) fn restart_launch(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    args: &Value,
) -> Result<Launch, String> {
    let pid = pid_arg(args)?;
    let target = known_ref(shared, tools, session_id, pid)
        .ok_or_else(|| format!("pid {pid} is not running"))?;
    let Some(launch) = tools
        .launches
        .of(target)
        .filter(|l| l.session_id == session_id)
    else {
        return Err(crate::guard_refusals::record(
            shared,
            session_id,
            crate::GuardKind::Process,
            crate::guard_refusals::step(shared, session_id, None),
            &format!(
                "pid {pid} was not started with process_start in this chat; only those can be restarted \
             (process_stop stops it)"
            ),
        ));
    };
    Ok(launch)
}

/// A restart whose stop did not finish starts nothing. The stop itself did run (signals went to the group, and some
/// of its members may have ended), so the reply is the stop's own result with its sentence and `restarted: false`,
/// not a refusal that says nothing was done.
fn not_restarted(mut stopped: Value) -> Value {
    stopped["restarted"] = json!(false);
    stopped
}

pub(super) fn process_restart(
    shared: &Shared,
    tools: &AgentTools,
    session_id: &str,
    args: &Value,
    spawned: tokio::sync::oneshot::Sender<Value>,
) -> Result<Value, String> {
    let pid = pid_arg(args)?;
    let target = known_ref(shared, tools, session_id, pid)
        .ok_or_else(|| format!("pid {pid} is not running"))?;
    let launch: Launch = serde_json::from_value(args["_vwRestart"].clone())
        .map_err(|_| "The restart's approved launch is unavailable.".to_owned())?;
    if launch.process != target || launch.session_id != session_id {
        return Err("The process changed since its restart was approved.".into());
    }
    if tools.launches.of(target).as_ref() != Some(&launch) {
        return Err("The process changed since its restart was approved.".into());
    }
    // A held job may still contain the old server listening on this port. Keep ordinary restarts reserved before
    // Stop, but reserve a job restart only after that exact job is confirmed gone.
    let stop_target = job_leftovers::named_by(shared, session_id, target)?;
    let held_job = job_leftovers::has_registered_job(shared, stop_target);
    let reserve = || {
        launch
            .port
            .map(|port| {
                shared
                    .procmon
                    .leases()
                    .reserve_restart(session_id, port, target)
                    .map_err(|e| e.to_string())
            })
            .transpose()
    };
    let mut reservation = if held_job { None } else { reserve()? };
    // A shell that has exited names what it left running in its job (Windows, where the job is the proof): the restart
    // ends that, as Stop does, and the shell stays the launch and reservation identity. Without a job nothing proves
    // that what an exited shell left running has ended, so a failed restart must not say that the old process was.
    let unproven = !vw_procmon::is_alive(target) && !job_leftovers::has_job_proof(shared, target);
    let stopped = stop_for(shared, tools, session_id, stop_target, true)?;
    if stopped["stopped"] != true {
        return Ok(not_restarted(stopped));
    }
    if held_job {
        reservation = match reserve() {
            Ok(reservation) => reservation,
            Err(error) => {
                let mut stopped = not_restarted(stopped);
                stopped["restartError"] = json!(error);
                stopped["nextStep"] = json!(
                    "The old process stopped but the new start failed. Check processes_list before trying again."
                );
                return Ok(stopped);
            }
        };
    }
    if stop_target != target {
        shared.procmon.registry().unregister_process(target);
        finish_launch(tools, target, "stopped");
    }
    let cwd = launch.cwd.to_string_lossy().into_owned();
    let mut started = match process_start(
        shared,
        tools,
        &StartRequest {
            session_id,
            command: &launch.command,
            cwd: Some(&cwd),
            port: launch.port,
        },
        Some(spawned),
        reservation,
    )
    .and_then(|started| {
        // The shell can start successfully and still have ended by the readiness observation.
        match started["status"]
            .as_str()
            .and_then(|status| status.strip_prefix("exited "))
        {
            Some(exit) => Err(format!(
                "The new command has already ended {exit}. Programs it started in the background may still be running."
            )),
            None => Ok(started),
        }
    }) {
        Ok(started) => started,
        Err(error) => {
            let mut stopped = not_restarted(stopped);
            if unproven {
                stopped["restartError"] = json!(error.replace(OLD_PROCESS_STOPPED, BACKGROUND_MAY_RUN));
                stopped["nextStep"] = json!(
                    "Programs it started in the background may still be running. Check processes_list before trying again."
                );
            } else {
                stopped["restartError"] = json!(error);
                stopped["nextStep"] = json!(
                    "The old process stopped but the new start failed. Check processes_list before trying again."
                );
            }
            return Ok(stopped);
        }
    };
    started["restartedFrom"] = json!(pid);
    Ok(started)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "process_lifecycle_finished_tests.rs"]
mod finished_tests;

#[cfg(all(test, windows))]
#[allow(clippy::unwrap_used)]
#[path = "process_lifecycle_job_tests.rs"]
mod job_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[path = "process_lifecycle_restart_tests.rs"]
mod restart_leftover_tests;
