//! Safe stop : stop a process and its group (Unix) or tree (Windows) only
//! when a FRESH scan proves it is what the caller may stop, then TERM -> wait -> KILL.
//!
//! Depends on: `os` (scan, liveness), `attribution`, `types`, nix (Unix signals), vw-platform (Windows
//! handle-pinned terminate). Called by: `monitor` (explicit stops, session end, quit, startup sweep).
//! Refusal order (every refusal leaves the process untouched): pid outside 2..=`i32::MAX` (0 = own group,
//! 1 = init, larger values turn negative in `kill(2)`; ShellX `checked_unix_process_id` @ e38c2b5c) ->
//! a registered shell's held job is checked before its PID's liveness (an exited shell can leave members); otherwise
//! gone (not an error) -> no start token -> start token differs (pid reused) -> another OS user -> this app
//! or an ancestor -> authority ([`Authority`]: a session needs a FACT owner, the user any session owner) ->
//! Unix: the group is the app's own group, or a live group member that is not the target's descendant fails
//! the same authority check.
//! Every proven member (the target and the members of its group that pass the checks above) is signalled on its
//! own, never the group id: Linux closes the pid-reuse window between the check and the signal with a pidfd
//! (`pidfd_open`, start token re-checked after opening, `pidfd_send_signal`); where there is no pidfd (macOS) the
//! identity is checked again right before the signal, and the few instructions between that check and the signal
//! remain. A numeric group signal could reach another group once the last member had exited and the id was reused,
//! or a process that joined the group after the plan was made, so none is sent. A pid and start token that matched
//! the planning snapshot do not authorize a handle opened afterwards (the process may have exited and the pid been
//! reused within one clock tick): every handle is opened first, before the target is signalled, and each member is
//! judged again in a fresh snapshot taken while its handle is held (same process, still in the group, still proven by
//! descent or by the authority); one that fails is skipped. After the first TERM the group is scanned once more for
//! members the caller owns on their own current provenance (the authority check; never descent from a process that was
//! signalled, whose pid may be another process by then), and they get the same open, confirm, signal order. A program
//! in the group that is not proven that way keeps running.
//! Windows has no TERM for console processes: the tree is terminated at once, each process through a handle
//! on which its start token was checked (proven on Windows 11 only). A process in the Job Object a registered agent
//! shell was started in ends with the whole job instead, through the job's handle (`job_stop`).

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::attribution::{Attributed, Attribution, Confidence, Inputs, Owner};
use crate::error::ScanError;
use crate::os;
use crate::registry::OwnProcessRegistry;
use crate::signal;
use crate::types::{ProcessInfo, ProcessRef, Snapshot};

#[cfg(all(test, unix))]
#[path = "stop_signal_tests.rs"]
mod signal_tests;

/// Stop timing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StopConfig {
    /// Wait after TERM before KILL. Default 3 s.
    pub term_grace: Duration,
    /// Wait after KILL. Default 2 s.
    pub kill_grace: Duration,
    /// Poll interval while waiting. Default 25 ms.
    pub poll: Duration,
}

impl Default for StopConfig {
    fn default() -> Self {
        Self {
            term_grace: Duration::from_secs(3),
            kill_grace: Duration::from_secs(2),
            poll: Duration::from_millis(25),
        }
    }
}

/// On whose authority a stop runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Authority {
    /// A session itself (its agent through the tool, or an automatic session action): the target must
    /// be attributed to that session **as a fact** (registered by this app, re-attached from the ledger, or a
    /// descendant of such a process). An owner that is only inferred (cwd in the folder, group membership)
    /// is refused: it may be the user's own process.
    Session(String),
    /// The user, after the UI showed name, pid and owner and the user confirmed: any process attributed to
    /// one of our sessions (fact or inferred). Never another app, another user's process or this app
    /// ("stop the owner only if it is one of ours").
    User,
    /// The process ledger: the identity was recorded by this app while it ran (startup sweep, quit).
    Ledger,
}

/// Why a stop was refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum StopRefusal {
    /// The pid can never be a safe target.
    #[error("pid {pid} is not a valid stop target")]
    InvalidPid {
        /// The pid.
        pid: u64,
    },
    /// The OS gives no start time, so pid reuse cannot be ruled out.
    #[error("pid {pid} has no readable start time")]
    NoStartToken {
        /// The pid.
        pid: u32,
    },
    /// Another process now has this pid.
    #[error("pid {pid} now belongs to another process (pid reused)")]
    PidReused {
        /// The pid.
        pid: u32,
    },
    /// Another OS user's process.
    #[error("pid {pid} belongs to another user")]
    ForeignUser {
        /// The pid.
        pid: u32,
    },
    /// This app or one of its ancestors.
    #[error("pid {pid} is this app or its parent")]
    ThisApp {
        /// The pid.
        pid: u32,
    },
    /// Attributed to someone else.
    #[error("pid {pid} does not belong to this chat")]
    #[serde(rename_all = "camelCase")]
    NotThisSession {
        /// The pid.
        pid: u32,
        /// Its owner.
        owner: Owner,
    },
    /// Attributed to the session only by inference (cwd, parent), not proven started by this app or the
    /// agent: a session may not stop it; the user may, after confirming.
    #[error("pid {pid} is not proven to be this chat's (started outside Vibe Work?)")]
    #[serde(rename_all = "camelCase")]
    NotProven {
        /// The pid.
        pid: u32,
        /// The (inferred) owner.
        owner: Owner,
    },
    /// Its process group is the app's own group.
    #[error("pid {pid} is in this app's process group {pgid}")]
    SharesAppGroup {
        /// The pid.
        pid: u32,
        /// The group.
        pgid: u32,
    },
    /// Not a process a deleted session left running: the "Left running" list stops only identities it
    /// holds.
    #[error("pid {pid} is not a process a deleted session left running")]
    NotLeftRunning {
        /// The pid.
        pid: u32,
    },
    /// A member of its group is not ours to stop.
    #[error("process group of pid {pid} also holds pid {member}, which is not this chat's")]
    #[serde(rename_all = "camelCase")]
    GroupShared {
        /// The pid.
        pid: u32,
        /// The foreign member.
        member: u32,
        /// The member's owner.
        owner: Owner,
    },
}

/// Why a stop failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StopError {
    /// Refused before anything was signalled.
    #[error(transparent)]
    Refused(#[from] StopRefusal),
    /// The OS tables could not be read.
    #[error(transparent)]
    Scan(#[from] ScanError),
    /// Signalling failed.
    #[error("signal to {pid} failed: {reason}")]
    Signal {
        /// The pid or group.
        pid: u32,
        /// The OS error.
        reason: String,
    },
}

/// What a stop did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopOutcome {
    /// The target.
    pub target: ProcessRef,
    /// It was already gone; nothing was signalled.
    pub already_gone: bool,
    /// The Unix process group whose proven members were signalled (one by one; the group id is never signalled).
    pub group: Option<u32>,
    /// Pids that were signalled (the target and the proven members of its group or tree).
    pub members: Vec<u32>,
    /// KILL was needed after TERM.
    pub escalated: bool,
    /// Every member is gone.
    pub gone: bool,
    /// Members still alive at the end.
    pub remaining: Vec<u32>,
    /// Ports the members listened on before the stop.
    pub ports: Vec<u16>,
    /// Milliseconds the stop took.
    pub took_ms: u64,
}

/// Stops `target` (and its group / tree) on `authority`. Blocking (sleeps while waiting); run it off the
/// async runtime.
///
/// # Errors
/// [`StopError::Refused`] with the reason before anything is signalled; `Scan` / `Signal` on OS failures.
pub fn stop(
    target: ProcessRef,
    authority: &Authority,
    inputs: &Inputs,
    registry: &OwnProcessRegistry,
    config: &StopConfig,
) -> Result<StopOutcome, StopError> {
    stop_inner(target, authority, inputs, registry, config, None, || {})
}

/// Result of stopping an app-created Unix process group (`stop_group`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupStopOutcome {
    /// No live member remains in the recorded process group.
    pub gone: bool,
    /// An escape was seen, or the leader exited before descendants could be checked reliably.
    pub left_group: bool,
}

/// Stops an app-created Unix process group (`TERM` -> `term_grace` -> `KILL` -> `kill_grace`) and waits
/// until no live member remains in `pgid`. Blocking; run off the async runtime.
///
/// # Errors
/// [`StopError::Refused`] if `pgid` is invalid, our own group, or holds a foreign/ancestor process;
/// `Scan` / `Signal` on OS failures.
pub fn stop_group(
    pgid: u32,
    leader: Option<ProcessRef>,
    config: &StopConfig,
) -> Result<GroupStopOutcome, StopError> {
    signal::stop_group(pgid, leader, config)
}

/// [`stop_group`] for a leader that is a child subreaper (Linux): descendants that left the group by
/// `setsid` or a double fork stay below the leader, so they are stopped too, and the outcome reports
/// `left_group` only for one that could not be stopped. Never use it for a leader that is not a subreaper:
/// its orphans are re-parented outside its tree, where this scan cannot see them.
///
/// # Errors
/// As [`stop_group`].
pub fn stop_group_tree(
    pgid: u32,
    leader: Option<ProcessRef>,
    config: &StopConfig,
) -> Result<GroupStopOutcome, StopError> {
    signal::stop_group_tree(pgid, leader, config)
}

/// Synchronous last-resort `SIGKILL` to an app-created Unix process group (for destructors).
/// Never signals group 0/1 or this process's own group.
pub fn kill_group_now(pgid: u32) {
    signal::kill_group_now(pgid);
}

/// Receipt-based stops require the exact registration in this admission snapshot, not just ancestry.
pub(crate) fn stop_registered(
    target: ProcessRef,
    session: &str,
    inputs: &Inputs,
    registry: &OwnProcessRegistry,
    config: &StopConfig,
) -> Result<StopOutcome, StopError> {
    stop_inner(
        target,
        &Authority::Session(session.to_owned()),
        inputs,
        registry,
        config,
        Some(session),
        || {},
    )
}

fn stop_inner(
    target: ProcessRef,
    authority: &Authority,
    inputs: &Inputs,
    registry: &OwnProcessRegistry,
    config: &StopConfig,
    exact_session: Option<&str>,
    before_signal: impl FnOnce(),
) -> Result<StopOutcome, StopError> {
    let started = Instant::now();
    if !(2..=i32::MAX.unsigned_abs()).contains(&target.pid) {
        return Err(StopRefusal::InvalidPid {
            pid: u64::from(target.pid),
        }
        .into());
    }
    let snapshot = os::snapshot()?;
    // The registered shell is the authority for its held job. Its PID may be gone or reused, and a member picked
    // by an earlier scan may already have exited; neither event changes the job's identity or session ownership.
    if let Authority::Session(session) = authority
        && let Some(own) = inputs
            .own
            .iter()
            .find(|own| own.process == target && own.class == crate::registry::ProcessClass::Agent)
        && let Some(shell_job) = inputs.jobs.iter().find(|job| job.shell == target)
        && registry.for_session(session).contains(own)
        && registry.jobs().contains(shell_job)
    {
        return stop_registered_shell_job(
            &snapshot,
            target,
            (session, exact_session),
            (own, &shell_job.job),
            config,
            before_signal,
            started,
        );
    }
    let Some(info) = snapshot.alive(target.pid) else {
        return Ok(gone_outcome(target, started));
    };
    let pid = target.pid;
    match info.start {
        None => return Err(StopRefusal::NoStartToken { pid }.into()),
        Some(start) if start != target.start => return Err(StopRefusal::PidReused { pid }.into()),
        Some(_) => {}
    }
    if info.same_user != Some(true) {
        return Err(StopRefusal::ForeignUser { pid }.into());
    }
    if snapshot.is_self_or_ancestor(pid) {
        return Err(StopRefusal::ThisApp { pid }.into());
    }
    // A current member of a registered job uses that held job. An exited member selected by an earlier listing
    // cannot make the job target a stale numeric PID: the shell's registered handle is rechecked below.
    if let Authority::Session(session) = authority {
        let attribution = Attribution::new(&snapshot, inputs);
        if let Some(live) = attribution.job_holding(pid)
            && live.own.session_id.as_deref() == Some(session.as_str())
            && registry.for_session(session).contains(live.own)
            && registry
                .jobs()
                .iter()
                .any(|job| job.shell == live.own.process && job.job == live.job)
        {
            let mut outcome = stop_registered_shell_job(
                &snapshot,
                live.own.process,
                (session, exact_session),
                (live.own, &live.job),
                config,
                before_signal,
                started,
            )?;
            outcome.target = target;
            return Ok(outcome);
        }
    }
    stop_live_process(
        &snapshot,
        target,
        info,
        authority,
        (inputs, registry, config, exact_session),
        before_signal,
        started,
    )
}

/// Applies ordinary live-process authority and signals only identities confirmed through held OS handles.
fn stop_live_process(
    snapshot: &Snapshot,
    target: ProcessRef,
    info: &ProcessInfo,
    authority: &Authority,
    context: (&Inputs, &OwnProcessRegistry, &StopConfig, Option<&str>),
    before_signal: impl FnOnce(),
    started: Instant,
) -> Result<StopOutcome, StopError> {
    let (inputs, registry, config, exact_session) = context;
    let pid = target.pid;
    let recorded = inputs;
    let trusted = protected_inputs(inputs, registry, authority);
    let inputs = &trusted;
    let mut attribution = Attribution::new(snapshot, inputs);
    let attributed = attribution.process(pid);
    if cfg!(unix)
        && matches!(authority, Authority::Session(_))
        && (recorded.own.iter().any(|entry| entry.process == target)
            || recorded.adopted.iter().any(|entry| entry.process == target))
        && !inputs.own.iter().any(|entry| entry.process == target)
    {
        return Err(StopRefusal::NotProven {
            pid,
            owner: attributed.owner,
        }
        .into());
    }
    if cfg!(unix)
        && matches!(authority, Authority::Ledger)
        && !inputs.own.iter().any(|entry| entry.process == target)
    {
        return Err(StopRefusal::NotProven {
            pid,
            owner: attributed.owner,
        }
        .into());
    }
    if let Some(session) = exact_session
        && !inputs
            .own
            .iter()
            .any(|entry| entry.process == target && entry.session_id.as_deref() == Some(session))
    {
        return Err(StopRefusal::NotProven {
            pid,
            owner: attributed.owner,
        }
        .into());
    }
    authorize(pid, &attributed, authority)?;
    let (plan, job) = match crate::job_stop::plan(snapshot, target, &mut attribution)? {
        Some((plan, job)) => (plan, Some(job)),
        None => (
            plan_members(snapshot, target, info.pgid, authority, &mut attribution)?,
            None,
        ),
    };
    let ports: Vec<u16> = plan
        .members
        .iter()
        .flat_map(|m| snapshot.ports_of(m.pid))
        .collect();
    before_signal();
    let (delivered, escalated, remaining, signalled) = if let Some(job) = &job {
        let (delivered, escalated, remaining) = crate::job_stop::end(&plan, job, config)?;
        let signalled = plan.members.iter().map(|member| member.pid).collect();
        (delivered, escalated, remaining, signalled)
    } else {
        // Unix members use handles pinned to their live identity; no numeric group signal is sent.
        let ran = signal::run_with(
            &plan,
            config,
            &mut StopProof {
                plan: &plan,
                inputs,
                registry: Some(registry),
                authority,
                exact_session,
            },
        )?;
        (
            ran.delivered,
            ran.escalated,
            ran.remaining,
            ran.signalled.iter().map(|member| member.pid).collect(),
        )
    };
    if !delivered {
        // Nothing was delivered, so Core must not send an upstream Stop (already_gone), but members that
        // still run are reported as remaining, never as stopped.
        let mut outcome = gone_outcome(target, started);
        outcome.gone = remaining.is_empty();
        outcome.remaining = remaining;
        return Ok(outcome);
    }
    Ok(StopOutcome {
        target,
        already_gone: false,
        group: plan.group,
        members: signalled,
        escalated,
        gone: remaining.is_empty(),
        remaining,
        ports,
        took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

fn stop_registered_shell_job(
    snapshot: &Snapshot,
    target: ProcessRef,
    authority: (&str, Option<&str>),
    registration: (&crate::registry::OwnProcess, &crate::jobs::JobRef),
    config: &StopConfig,
    before_signal: impl FnOnce(),
    started: Instant,
) -> Result<StopOutcome, StopError> {
    let (session, exact_session) = authority;
    let (own, job) = registration;
    if own.session_id.as_deref() != Some(session)
        || exact_session.is_some_and(|exact| exact != session)
    {
        return Err(StopRefusal::NotThisSession {
            pid: target.pid,
            owner: crate::attribution::Owner::Session {
                session_id: own.session_id.clone().unwrap_or_default(),
            },
        }
        .into());
    }
    let Some(plan) = crate::job_stop::registered_plan(snapshot, target, job)? else {
        return Ok(gone_outcome(target, started));
    };
    let ports: Vec<u16> = plan
        .members
        .iter()
        .flat_map(|m| snapshot.ports_of(m.pid))
        .collect();
    before_signal();
    let (delivered, escalated, remaining) = crate::job_stop::end(&plan, job, config)?;
    Ok(StopOutcome {
        target,
        already_gone: !delivered,
        group: None,
        members: plan.members.iter().map(|m| m.pid).collect(),
        escalated,
        gone: remaining.is_empty(),
        remaining,
        ports,
        took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

#[path = "stop_proof.rs"]
mod proof;
use proof::{StopProof, protected_inputs};
#[cfg(all(test, unix))]
use proof::{confirmed, proven_now};

/// The authority check for one process (the target, or a group member that is not its descendant).
pub(crate) fn authorize(
    pid: u32,
    result: &Attributed,
    authority: &Authority,
) -> Result<(), StopRefusal> {
    let owner = result.owner.clone();
    match authority {
        Authority::Session(session) => {
            if owner.session() != Some(session.as_str()) {
                return Err(StopRefusal::NotThisSession { pid, owner });
            }
            if result.confidence != Some(Confidence::Fact) {
                return Err(StopRefusal::NotProven { pid, owner });
            }
            Ok(())
        }
        Authority::User => {
            if owner.session().is_none() {
                return Err(StopRefusal::NotThisSession { pid, owner });
            }
            Ok(())
        }
        Authority::Ledger => Ok(()),
    }
}

fn gone_outcome(target: ProcessRef, started: Instant) -> StopOutcome {
    StopOutcome {
        target,
        already_gone: true,
        group: None,
        members: Vec::new(),
        escalated: false,
        gone: true,
        remaining: Vec::new(),
        ports: Vec::new(),
        took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// What will be signalled.
pub(crate) struct Plan {
    /// Unix group to signal (Windows: `None`, the members are terminated one by one).
    pub(crate) group: Option<u32>,
    /// Every process that must be gone afterwards (target first).
    pub(crate) members: Vec<ProcessRef>,
    /// The target.
    pub(crate) target: ProcessRef,
    /// Process names of the members (for error texts; Windows names the member a terminate failed on).
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only the Windows signal path reports names")
    )]
    pub(crate) names: std::collections::HashMap<u32, String>,
}

impl Plan {
    /// Members that still run as the same process (used when nothing was signalled).
    pub(crate) fn alive_members(&self) -> Vec<u32> {
        self.members
            .iter()
            .filter(|member| os::is_alive(**member))
            .map(|member| member.pid)
            .collect()
    }
}

/// Unix: the target's group (refusing the app's own group and groups with foreign members). Windows: the
/// target and its start-consistent descendants.
fn plan_members(
    snapshot: &Snapshot,
    target: ProcessRef,
    pgid: Option<u32>,
    authority: &Authority,
    attribution: &mut Attribution<'_>,
) -> Result<Plan, StopRefusal> {
    let target_pid = target.pid;
    let unix_group = if cfg!(unix) { pgid } else { None };
    if let Some(g) = unix_group {
        if Some(g) == snapshot.me.pgid {
            return Err(StopRefusal::SharesAppGroup {
                pid: target_pid,
                pgid: g,
            });
        }
        if g <= 1 {
            return Err(StopRefusal::InvalidPid { pid: u64::from(g) });
        }
    }
    let mut members = vec![target];
    for process in snapshot
        .processes
        .values()
        .filter(|p| p.alive && p.pid != target_pid)
    {
        let in_scope = match unix_group {
            Some(g) => process.pgid == Some(g),
            None => snapshot.descends_from(process.pid, target),
        };
        if !in_scope {
            continue;
        }
        let member = process.pid;
        if process.same_user != Some(true) || snapshot.is_self_or_ancestor(member) {
            return Err(StopRefusal::GroupShared {
                pid: target_pid,
                member,
                owner: attribution.process(member).owner,
            });
        }
        // A descendant of the target belongs to the tree being stopped; any other group member must pass
        // the same authority check as the target (facts for a session, any session for the user); the
        // ledger authority knows no sessions and refuses it.
        if !snapshot.descends_from(member, target) {
            let result = attribution.process(member);
            let owner = result.owner.clone();
            let allowed = !matches!(authority, Authority::Ledger)
                && authorize(member, &result, authority).is_ok();
            if !allowed {
                return Err(StopRefusal::GroupShared {
                    pid: target_pid,
                    member,
                    owner,
                });
            }
        }
        if let Some(reference) = process.reference() {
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
    Ok(Plan {
        group: unix_group,
        members,
        target,
        names,
    })
}
