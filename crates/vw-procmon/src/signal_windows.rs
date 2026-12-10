//! Windows handle-pinned Stop implementation, called by the signal module.
//! Terminate each member through a handle on which its start token was checked, target first (so it
//! cannot respawn children while they are terminated).
use crate::os;
use crate::stop::{GroupStopOutcome, Plan, StopConfig, StopError};
use crate::types::ProcessRef;
use vw_platform::{TerminateError, terminate_verified_outcome};

/// Returns (target signalled, escalated = false, remaining pids).
pub(crate) fn run(plan: &Plan, config: &StopConfig) -> Result<(bool, bool, Vec<u32>), StopError> {
    debug_assert_eq!(plan.members.first(), Some(&plan.target));
    let mut remaining = Vec::new();
    for member in &plan.members {
        match terminate_verified_outcome(member.pid, member.start.0, config.kill_grace) {
            Ok(outcome) => {
                if *member == plan.target && !outcome.delivered {
                    return Ok((false, false, plan.alive_members()));
                }
                if !outcome.exited {
                    remaining.push(member.pid);
                }
            }
            // Gone already (cannot open / another process now) unless it still runs as itself.
            Err(TerminateError::Open(_) | TerminateError::Reused { .. }) => {
                if *member == plan.target {
                    if os::is_alive(*member) {
                        return Err(StopError::Signal {
                            pid: member.pid,
                            reason: "could not terminate the verified target".to_owned(),
                        });
                    }
                    return Ok((false, false, plan.alive_members()));
                }
                if os::is_alive(*member) {
                    remaining.push(member.pid);
                }
            }
            Err(e) => {
                let name = plan.names.get(&member.pid).map_or("?", String::as_str);
                let role = if *member == plan.target {
                    "target"
                } else {
                    "tree member"
                };
                return Err(StopError::Signal {
                    pid: member.pid,
                    reason: format!("{e} ({role} {name})"),
                });
            }
        }
    }
    Ok((true, false, remaining))
}

/// What a stop did (Windows terminates every plan member through its own verified handle).
pub(crate) struct Ran {
    pub(crate) delivered: bool,
    pub(crate) escalated: bool,
    pub(crate) remaining: Vec<u32>,
    pub(crate) signalled: Vec<ProcessRef>,
}

pub(crate) fn run_with(
    plan: &Plan,
    config: &StopConfig,
    _proof: &mut dyn super::Proof,
) -> Result<Ran, StopError> {
    let (delivered, escalated, remaining) = run(plan, config)?;
    Ok(Ran {
        delivered,
        escalated,
        remaining,
        signalled: if delivered {
            plan.members.clone()
        } else {
            Vec::new()
        },
    })
}

pub(crate) fn stop_group(
    pgid: u32,
    _leader: Option<ProcessRef>,
    _config: &StopConfig,
) -> Result<GroupStopOutcome, StopError> {
    Err(StopError::Signal {
        pid: pgid,
        reason: "unsupported platform".to_owned(),
    })
}

pub(crate) fn stop_group_tree(
    pgid: u32,
    leader: Option<ProcessRef>,
    config: &StopConfig,
) -> Result<GroupStopOutcome, StopError> {
    stop_group(pgid, leader, config)
}

pub(crate) fn kill_group_now(_pgid: u32) {}
