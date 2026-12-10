//! Sending the stop: Unix TERM to the target (a pidfd on Linux) and its process group, wait, re-verify,
//! KILL; Windows a handle-pinned, start-token-checked `TerminateProcess` per tree member. Split out of `stop`
//! (which decides WHAT may be stopped); this module only carries out a `stop::Plan`.
//!
//! Depends on: `os` (liveness, identity), nix (Unix signals), rustix (Linux pidfd), vw-platform (Windows).
//! Called by: `stop` only.

/// What a stop asks of its caller around the handles it holds. A pid and start token that matched an earlier snapshot
/// prove nothing about a handle opened later: the process may have exited and the pid been reused within one clock
/// tick, so every handle is opened first and judged again in a fresh look taken while it is held.
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix signal path asks for proof")
)]
pub(crate) trait Proof {
    /// Of `held` (handles already open, nothing signalled to them yet), the ones that are still proven in a fresh
    /// look: the same process, still in the planned group, and still the caller's by independent provenance (a
    /// descendant of the verified target, or the same authority check as the plan). A late candidate (opened after
    /// the first TERM) has no target to descend from: it must pass the authority check on its own.
    ///
    /// # Errors
    /// The OS tables could not be read.
    fn confirm(
        &mut self,
        held: &[crate::types::ProcessRef],
    ) -> Result<Vec<crate::types::ProcessRef>, crate::stop::StopError>;

    /// What else the planned group holds that this caller is proven to own now, on its own current provenance and
    /// never through a process that was signalled earlier (its pid may have been reused). Candidates only: each is
    /// opened and confirmed before it is signalled. `signalled` are the processes signalled so far (skipped).
    ///
    /// # Errors
    /// The OS tables could not be read.
    fn newly_proven(
        &mut self,
        signalled: &[crate::types::ProcessRef],
    ) -> Result<Vec<crate::types::ProcessRef>, crate::stop::StopError>;
}

#[cfg(unix)]
mod imp {
    //! TERM the proven members one by one (each through a pidfd on Linux), wait, KILL, wait. No numeric group
    //! signal is sent here: a group id can name another group by the time it is signalled (its last member may
    //! have exited and the id been reused), and a process that joined the group after the plan was made was
    //! never proven. Only `stop_group` and `kill_group_now`, for groups the app created itself, signal a group id.
    use std::thread::sleep;
    use std::time::Instant;

    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    use crate::attribution::{Attribution, Inputs};
    use crate::os;
    use crate::stop::{GroupStopOutcome, Plan, StopConfig, StopError, StopRefusal};
    use crate::types::{ProcessInfo, ProcessRef, Snapshot};

    pub(crate) fn send_group(group: u32, signal: Signal) -> Result<(), StopError> {
        let raw = i32::try_from(group).map_err(|_| StopError::Signal {
            pid: group,
            reason: "group id out of range".to_owned(),
        })?;
        #[cfg(test)]
        group_signals::note();
        match killpg(Pid::from_raw(raw), signal) {
            Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
            // macOS answers EPERM for a group whose members have all exited but are not reaped yet (the
            // target died from the TERM a moment ago and its parent has not waited yet); Linux delivers and
            // succeeds. Such a group is stopped. A live member (another user's process) keeps the error.
            #[cfg(target_os = "macos")]
            Err(nix::errno::Errno::EPERM)
                if vw_platform::group_has_live_member(group) == Some(false) =>
            {
                Ok(())
            }
            Err(e) => Err(StopError::Signal {
                pid: group,
                reason: e.to_string(),
            }),
        }
    }

    fn wait(members: &[ProcessRef], grace: std::time::Duration, config: &StopConfig) -> Vec<u32> {
        let deadline = Instant::now() + grace;
        loop {
            let alive: Vec<u32> = members
                .iter()
                .filter(|m| os::is_alive(**m))
                .map(|m| m.pid)
                .collect();
            if alive.is_empty() || Instant::now() >= deadline {
                return alive;
            }
            sleep(config.poll);
        }
    }

    /// The target, pinned on Linux by a pidfd that was opened after the snapshot and whose process was
    /// re-verified by start token; elsewhere (or on kernels without pidfd) signalled by pid.
    struct Pinned {
        target: ProcessRef,
        #[cfg(target_os = "linux")]
        fd: Option<std::os::fd::OwnedFd>,
    }

    impl Pinned {
        /// `Ok(None)` when the target is gone; a refusal when its pid now belongs to another process.
        fn open(target: ProcessRef) -> Result<Option<Self>, StopError> {
            Self::open_with(target, false)
        }

        /// Like [`Self::open`], but a target that cannot be pinned by a pidfd is an error: no signal may be sent
        /// to it by raw pid, because the pid could be reused between the check and the signal.
        fn open_pinned(target: ProcessRef) -> Result<Option<Self>, StopError> {
            Self::open_with(target, true)
        }

        fn open_with(target: ProcessRef, require_pidfd: bool) -> Result<Option<Self>, StopError> {
            #[cfg(target_os = "linux")]
            let fd = {
                use rustix::io::Errno;
                use rustix::process::{PidfdFlags, pidfd_open};
                let Some(pid) = i32::try_from(target.pid)
                    .ok()
                    .and_then(rustix::process::Pid::from_raw)
                else {
                    return Err(StopError::Signal {
                        pid: target.pid,
                        reason: "pid out of range".to_owned(),
                    });
                };
                #[cfg(test)]
                let injected = pidfd_fail_hook::errno();
                #[cfg(not(test))]
                let injected: Option<Errno> = None;
                match injected.map_or_else(|| pidfd_open(pid, PidfdFlags::empty()), Err) {
                    Ok(fd) => Some(fd),
                    Err(Errno::SRCH) => return Ok(None),
                    // A kernel without pidfd_open (before 5.3): the re-checked pid is all there is.
                    Err(Errno::NOSYS) => None,
                    // Anything else (no descriptors left, no permission, ...) is not a missing feature: the stop is
                    // refused instead of going on through the weaker path of a raw pid.
                    Err(error) => {
                        return Err(StopError::Signal {
                            pid: target.pid,
                            reason: format!(
                                "pidfd_open failed ({error}); not signalled by raw pid"
                            ),
                        });
                    }
                }
            };
            // Re-verify AFTER opening: if the start token still matches, the pidfd (if any) refers to the
            // verified process, because a pid cannot be reused while its process lives.
            if !os::is_alive(target) {
                return match os::identity(target.pid) {
                    Some(_) => Err(StopError::Refused(crate::stop::StopRefusal::PidReused {
                        pid: target.pid,
                    })),
                    None => Ok(None),
                };
            }
            #[cfg(target_os = "linux")]
            if require_pidfd && fd.is_none() {
                return Err(StopError::Signal {
                    pid: target.pid,
                    reason: "pidfd unavailable; not signalled by raw pid".to_owned(),
                });
            }
            #[cfg(not(target_os = "linux"))]
            let _ = require_pidfd;
            Ok(Some(Self {
                target,
                #[cfg(target_os = "linux")]
                fd,
            }))
        }

        /// True only when the OS accepted a signal for this pinned target.
        fn signal(&self, signal: Signal) -> Result<bool, StopError> {
            let failed = |reason: String| StopError::Signal {
                pid: self.target.pid,
                reason,
            };
            #[cfg(target_os = "linux")]
            if let Some(fd) = &self.fd {
                let sig = if signal == Signal::SIGKILL {
                    rustix::process::Signal::KILL
                } else {
                    rustix::process::Signal::TERM
                };
                return match rustix::process::pidfd_send_signal(fd, sig) {
                    Ok(()) => Ok(true),
                    Err(rustix::io::Errno::SRCH) => Ok(false),
                    Err(e) => Err(failed(e.to_string())),
                };
            }
            let raw = i32::try_from(self.target.pid)
                .map_err(|_| failed("pid out of range".to_owned()))?;
            // No pidfd (macOS, a kernel before 5.3): the identity is checked again right before the signal. The
            // few instructions between that check and `kill` remain: a pid cannot be pinned without a handle.
            if !os::is_alive(self.target) {
                return Ok(false);
            }
            match nix::sys::signal::kill(Pid::from_raw(raw), signal) {
                Ok(()) => Ok(true),
                Err(nix::errno::Errno::ESRCH) => Ok(false),
                Err(e) => Err(failed(e.to_string())),
            }
        }
    }

    /// What a stop did.
    pub(crate) struct Ran {
        /// The target was signalled.
        pub(crate) delivered: bool,
        /// KILL was needed after TERM.
        pub(crate) escalated: bool,
        /// Members still alive at the end.
        pub(crate) remaining: Vec<u32>,
        /// The processes that were signalled, each through its own pinned handle.
        pub(crate) signalled: Vec<ProcessRef>,
    }

    /// Opens a handle on each candidate that is not held yet. Nothing is signalled here.
    fn open_all(candidates: &[ProcessRef], held: &mut Vec<Pinned>) -> Result<(), StopError> {
        for candidate in candidates {
            if held.iter().any(|pinned| pinned.target == *candidate) {
                continue;
            }
            match Pinned::open(*candidate) {
                Ok(Some(pinned)) => held.push(pinned),
                // Ended already, or its pid is another process now: nothing of ours to signal.
                Ok(None) | Err(StopError::Refused(StopRefusal::PidReused { .. })) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// A caller that proves everything it is asked about (tests of the signalling itself).
    #[cfg(test)]
    struct AllProven;

    #[cfg(test)]
    impl super::Proof for AllProven {
        fn confirm(&mut self, held: &[ProcessRef]) -> Result<Vec<ProcessRef>, StopError> {
            Ok(held.to_vec())
        }

        fn newly_proven(
            &mut self,
            _signalled: &[ProcessRef],
        ) -> Result<Vec<ProcessRef>, StopError> {
            Ok(Vec::new())
        }
    }

    /// Returns (target signalled, escalated, remaining pids).
    #[cfg(test)]
    pub(crate) fn run(
        plan: &Plan,
        config: &StopConfig,
    ) -> Result<(bool, bool, Vec<u32>), StopError> {
        let ran = run_with(plan, config, &mut AllProven)?;
        Ok((ran.delivered, ran.escalated, ran.remaining))
    }

    /// Opens a handle on the target and on every other member of the plan FIRST, before anything is signalled (the
    /// target still being alive keeps its children's parent chain), takes a fresh look through `proof` while the
    /// handles are held and drops every member that is no longer proven, then sends TERM to the target and the other
    /// members through those handles. One more look after the first TERM finds members this caller owns by their own
    /// current provenance, never through a process signalled earlier (its pid may be another process by then): their
    /// handles are opened, they are confirmed in yet another fresh look, and only then sent TERM. What still runs
    /// gets KILL through the same handles. No numeric group is ever signalled.
    pub(crate) fn run_with(
        plan: &Plan,
        config: &StopConfig,
        proof: &mut dyn super::Proof,
    ) -> Result<Ran, StopError> {
        let nothing = || Ran {
            delivered: false,
            escalated: false,
            remaining: plan.alive_members(),
            signalled: Vec::new(),
        };
        let Some(target) = Pinned::open(plan.target)? else {
            // The target ended after the snapshot and before it could be pinned. Nothing was signalled, so the
            // other members were not stopped by this call: those still alive are reported, not assumed gone.
            return Ok(nothing());
        };
        let mut held = vec![target];
        open_all(&plan.members, &mut held)?;
        let opened: Vec<ProcessRef> = held.iter().map(|pinned| pinned.target).collect();
        let proven = proof.confirm(&opened)?;
        held.retain(|pinned| proven.contains(&pinned.target));
        if held
            .first()
            .is_none_or(|pinned| pinned.target != plan.target)
        {
            // The target is no longer proven (another process holds its pid, or it left the group): signal nothing.
            return Ok(nothing());
        }
        if !held[0].signal(Signal::SIGTERM)? {
            // The OS delivered nothing: members that still run were not stopped by this call.
            return Ok(nothing());
        }
        #[cfg(test)]
        pause_hook::fire();
        // A member whose TERM was not delivered (it had ended already) is not a signalled process: it is dropped
        // here, so it is never reported as stopped and never named as an ancestor of anything.
        let mut delivered = vec![held.swap_remove(0)];
        for pinned in held {
            if pinned.signal(Signal::SIGTERM)? {
                delivered.push(pinned);
            }
        }
        let mut held = delivered;
        let mut members: Vec<ProcessRef> = held.iter().map(|pinned| pinned.target).collect();
        let fresh: Vec<ProcessRef> = proof
            .newly_proven(&members)?
            .into_iter()
            .filter(|candidate| !members.contains(candidate))
            .collect();
        let mut later = Vec::new();
        open_all(&fresh, &mut later)?;
        let opened: Vec<ProcessRef> = later.iter().map(|pinned| pinned.target).collect();
        let proven = proof.confirm(&opened)?;
        later.retain(|pinned| proven.contains(&pinned.target));
        for pinned in later {
            if pinned.signal(Signal::SIGTERM)? {
                members.push(pinned.target);
                held.push(pinned);
            }
        }
        let remaining = wait(&members, config.term_grace, config);
        let ran = |escalated: bool, remaining: Vec<u32>| Ran {
            delivered: true,
            escalated,
            remaining,
            signalled: members.clone(),
        };
        if remaining.is_empty() {
            return Ok(ran(false, remaining));
        }
        // Only members that are still the same identities are waited for and signalled again.
        if !members.iter().any(|m| os::is_alive(*m)) {
            return Ok(ran(false, Vec::new()));
        }
        for pinned in &held {
            let _ = pinned.signal(Signal::SIGKILL)?;
        }
        Ok(ran(true, wait(&members, config.kill_grace, config)))
    }

    fn has_escaped_descendant(snapshot: &Snapshot, pgid: u32, leader: Option<ProcessRef>) -> bool {
        let Some(target) = leader else {
            return false;
        };
        let Some(info) = snapshot.alive(target.pid) else {
            return false;
        };
        if info.start != Some(target.start) {
            return false;
        }
        if info.pgid != Some(pgid) {
            return true;
        }
        snapshot.processes.values().any(|p| {
            p.alive
                && p.pid != target.pid
                && p.pgid != Some(pgid)
                && snapshot.descends_from(p.pid, target)
        })
    }

    fn validate_group(snapshot: &Snapshot, pgid: u32) -> Result<(), StopError> {
        if snapshot.me.pgid == Some(pgid) {
            return Err(StopRefusal::SharesAppGroup { pid: pgid, pgid }.into());
        }
        for process in snapshot
            .processes
            .values()
            .filter(|p| p.alive && p.pgid == Some(pgid))
        {
            if process.same_user != Some(true) || snapshot.is_self_or_ancestor(process.pid) {
                return Err(StopRefusal::GroupShared {
                    pid: pgid,
                    member: process.pid,
                    owner: Attribution::new(snapshot, &Inputs::default())
                        .process(process.pid)
                        .owner,
                }
                .into());
            }
        }
        Ok(())
    }

    fn group_alive(pgid: u32) -> Result<bool, StopError> {
        if let Some(alive) = os::group_has_live_member(pgid) {
            Ok(alive)
        } else {
            let snap = os::snapshot()?;
            Ok(snap
                .processes
                .values()
                .any(|p| p.alive && p.pgid == Some(pgid)))
        }
    }

    fn wait_group_empty(
        pgid: u32,
        grace: std::time::Duration,
        poll: std::time::Duration,
    ) -> Result<bool, StopError> {
        let deadline = Instant::now() + grace;
        loop {
            if !group_alive(pgid)? {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            sleep(poll);
        }
    }

    pub(crate) fn stop_group(
        pgid: u32,
        leader: Option<ProcessRef>,
        config: &StopConfig,
    ) -> Result<GroupStopOutcome, StopError> {
        if !(2..=i32::MAX.unsigned_abs()).contains(&pgid) {
            return Err(StopRefusal::InvalidPid {
                pid: u64::from(pgid),
            }
            .into());
        }
        let snapshot = os::snapshot()?;
        validate_group(&snapshot, pgid)?;
        // Once the recorded leader has exited, an out-of-group child can have been reparented
        // before this scan. An empty group then proves only that the group is empty, not that every
        // key-bearing descendant stopped. Keep that uncertainty in the receipt.
        let leader_unavailable = leader.is_none_or(|target| {
            snapshot
                .alive(target.pid)
                .is_none_or(|info| info.start != Some(target.start))
        });
        let mut left_group = leader_unavailable || has_escaped_descendant(&snapshot, pgid, leader);
        if !snapshot
            .processes
            .values()
            .any(|p| p.alive && p.pgid == Some(pgid))
        {
            return Ok(GroupStopOutcome {
                gone: true,
                left_group,
            });
        }
        send_group(pgid, Signal::SIGTERM)?;
        if wait_group_empty(pgid, config.term_grace, config.poll)? {
            let after = os::snapshot()?;
            left_group |= has_escaped_descendant(&after, pgid, leader);
            return Ok(GroupStopOutcome {
                gone: true,
                left_group,
            });
        }
        let mid = os::snapshot()?;
        validate_group(&mid, pgid)?;
        left_group |= has_escaped_descendant(&mid, pgid, leader);
        if !mid
            .processes
            .values()
            .any(|p| p.alive && p.pgid == Some(pgid))
        {
            return Ok(GroupStopOutcome {
                gone: true,
                left_group,
            });
        }
        send_group(pgid, Signal::SIGKILL)?;
        let gone = wait_group_empty(pgid, config.kill_grace, config.poll)?;
        if gone {
            let after = os::snapshot()?;
            left_group |= has_escaped_descendant(&after, pgid, leader);
        }
        Ok(GroupStopOutcome { gone, left_group })
    }

    /// Alive processes that descend from the live `leader` by parent chain while sitting outside `pgid`.
    /// When the leader is a child subreaper this includes helpers that double-forked and `setsid` away.
    fn escaped_descendants(snapshot: &Snapshot, pgid: u32, leader: ProcessRef) -> Vec<ProcessRef> {
        snapshot
            .processes
            .values()
            .filter(|p| p.alive && p.pid != leader.pid && p.pgid != Some(pgid))
            .filter(|p| snapshot.descends_from(p.pid, leader))
            .filter_map(ProcessInfo::reference)
            .collect()
    }

    /// Like [`stop_group`], but first stops every descendant of the still-living `leader` that left the group
    /// (TERM, then KILL, each pinned by identity), re-scanning while the leader lives so grandchildren that
    /// the stop re-parents to it are caught too. Only meaningful when the leader is a child subreaper: then an
    /// orphaned helper stays below it and is seen and stopped here; a helper that is stopped is no longer an
    /// escape. One that survives the KILL, or a leader that is already gone, still reports `left_group`.
    pub(crate) fn stop_group_tree(
        pgid: u32,
        leader: Option<ProcessRef>,
        config: &StopConfig,
    ) -> Result<GroupStopOutcome, StopError> {
        // Stopping a descendant is best effort: an OS error or a survivor is recorded as an escape and the
        // group stop below still runs, so a failure here can never skip the stop or turn into a confirmation.
        let mut unstopped = false;
        if let Some(leader) = leader {
            for _ in 0..8 {
                let snapshot = os::snapshot()?;
                validate_group(&snapshot, pgid)?;
                if snapshot
                    .alive(leader.pid)
                    .is_none_or(|info| info.start != Some(leader.start))
                {
                    break;
                }
                let escaped = escaped_descendants(&snapshot, pgid, leader);
                if escaped.is_empty() {
                    break;
                }
                let mut pinned = Vec::new();
                for target in &escaped {
                    // A pidfd is required here: without one the target is left alone and reported.
                    match Pinned::open_pinned(*target) {
                        Ok(Some(p)) => {
                            unstopped |= p.signal(Signal::SIGTERM).is_err();
                            pinned.push(p);
                        }
                        Ok(None) => {}
                        Err(_) => unstopped = true,
                    }
                }
                if pinned.is_empty() {
                    if unstopped {
                        // Nothing could be signalled: waiting or re-scanning cannot change that.
                        break;
                    }
                    continue;
                }
                let waiting: Vec<ProcessRef> = pinned.iter().map(|p| p.target).collect();
                if !wait(&waiting, config.term_grace, config).is_empty() {
                    for p in &pinned {
                        unstopped |= p.signal(Signal::SIGKILL).is_err();
                    }
                    unstopped |= !wait(&waiting, config.kill_grace, config).is_empty();
                }
            }
        }
        // Residual window, documented rather than hidden: a process the server forks out of the group after
        // the last scan above and while it handles TERM is not seen, because the leader is gone by then.
        stop_group(pgid, leader, config).map(|mut outcome| {
            outcome.left_group |= unstopped;
            outcome
        })
    }

    pub(crate) fn kill_group_now(pgid: u32) {
        if let Ok(raw) = i32::try_from(pgid)
            && raw > 1
            && Pid::from_raw(raw) != nix::unistd::getpgrp()
        {
            let _ = send_group(pgid, Signal::SIGKILL);
        }
    }

    /// Test-only: makes `pidfd_open` fail on this thread, to prove that only a kernel without pidfd (ENOSYS) falls
    /// back to signalling by a re-checked pid.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) mod pidfd_fail_hook {
        use std::cell::Cell;
        thread_local!(static FAIL: Cell<i32> = const { Cell::new(0) });
        /// `pidfd_open` fails with `EMFILE` (no descriptors left) while armed.
        pub(crate) fn set(on: bool) {
            set_errno(if on {
                rustix::io::Errno::MFILE.raw_os_error()
            } else {
                0
            });
        }
        /// `pidfd_open` fails with this errno (0: off).
        pub(crate) fn set_errno(raw: i32) {
            FAIL.with(|f| f.set(raw));
        }
        pub(crate) fn errno() -> Option<rustix::io::Errno> {
            let raw = FAIL.with(Cell::get);
            (raw != 0).then(|| rustix::io::Errno::from_raw_os_error(raw))
        }
    }

    /// Test-only: runs once on this thread right after the target was signalled, before any other member is
    /// (a synchronized pause for a test that changes the process table between the two).
    #[cfg(test)]
    pub(crate) mod pause_hook {
        use std::cell::RefCell;
        type Hook = Box<dyn FnOnce()>;
        thread_local!(static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) });
        pub(crate) fn set(hook: impl FnOnce() + 'static) {
            HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
        }
        pub(crate) fn fire() {
            let hook = HOOK.with(|h| h.borrow_mut().take());
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    /// Test-only: counts the numeric group signals sent on this thread.
    #[cfg(test)]
    pub(crate) mod group_signals {
        use std::cell::Cell;
        thread_local!(static SENT: Cell<u32> = const { Cell::new(0) });
        pub(crate) fn count() -> u32 {
            SENT.with(Cell::get)
        }
        pub(super) fn note() {
            SENT.with(|c| c.set(c.get() + 1));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn exited_after_pin_reports_no_delivered_signal() {
            let mut child =
                crate::test_spawn::spawn(vw_platform::process_command::hidden("sleep").arg("600"))
                    .unwrap();
            let target = os::identity(child.id()).unwrap();
            let pinned = Pinned::open(target).unwrap().unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(!pinned.signal(Signal::SIGTERM).unwrap());
        }

        #[test]
        fn live_pinned_target_reports_delivered_signal() {
            let mut child =
                crate::test_spawn::spawn(vw_platform::process_command::hidden("sleep").arg("600"))
                    .unwrap();
            let target = os::identity(child.id()).unwrap();
            let pinned = Pinned::open(target).unwrap().unwrap();
            let delivered = pinned.signal(Signal::SIGTERM).unwrap();
            if !delivered {
                child.kill().unwrap();
            }
            child.wait().unwrap();
            assert!(delivered);
        }
    }
}

#[cfg(windows)]
#[path = "signal_windows.rs"]
mod imp;

#[cfg(not(any(unix, windows)))]
mod imp {
    use crate::stop::{GroupStopOutcome, Plan, StopConfig, StopError};
    use crate::types::ProcessRef;

    pub(crate) struct Ran {
        pub(crate) delivered: bool,
        pub(crate) escalated: bool,
        pub(crate) remaining: Vec<u32>,
        pub(crate) signalled: Vec<ProcessRef>,
    }

    pub(crate) fn run_with(
        plan: &Plan,
        _config: &StopConfig,
        _proof: &mut dyn super::Proof,
    ) -> Result<Ran, StopError> {
        Err(StopError::Signal {
            pid: plan.target.pid,
            reason: "unsupported platform".to_owned(),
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
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) use imp::pidfd_fail_hook;
#[cfg(all(test, unix))]
pub(crate) use imp::{group_signals, pause_hook};
pub(crate) use imp::{kill_group_now, run_with, stop_group, stop_group_tree};

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod race_tests {
    use super::imp::run;
    use crate::os;
    use crate::stop::{Plan, StopConfig};
    use std::process::Stdio;

    fn sleeper() -> std::process::Child {
        crate::test_spawn::spawn(
            vw_platform::process_command::hidden("sleep")
                .arg("30")
                .stdout(Stdio::null()),
        )
        .expect("sleep starts")
    }

    /// The target is gone before it can be pinned while another member of the plan still runs: no signal is sent,
    /// and the live member is reported as remaining, so the reply cannot say that it stopped.
    #[test]
    fn a_member_that_still_runs_is_reported_when_the_target_ended_before_it_was_pinned() {
        let mut gone = sleeper();
        let target = os::identity(gone.id()).expect("the target runs");
        gone.kill().unwrap();
        gone.wait().unwrap();
        let mut live = sleeper();
        let member = os::identity(live.id()).expect("the member runs");
        let plan = Plan {
            group: None,
            members: vec![target, member],
            target,
            names: std::collections::HashMap::new(),
        };
        let (delivered, escalated, remaining) = run(&plan, &StopConfig::default()).unwrap();
        let still_alive = os::is_alive(member);
        live.kill().unwrap();
        live.wait().unwrap();
        assert!(!delivered, "nothing was delivered to the gone target");
        assert!(!escalated);
        assert!(still_alive, "this call sent no signal to the member");
        assert_eq!(remaining, vec![member.pid]);
    }
}
