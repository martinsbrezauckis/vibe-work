//! Windows: a Job Object the code that started a registered agent shell keeps a handle to, as the monitor sees it.
//!
//! The shell is started inside the job, so the job holds the shell and, whatever its parent links, every process the
//! shell started (a Windows process keeps no parent once its parent exited, so descent stops at an exited shell).
//! No process can join the job from outside (it is unnamed and its handle is not inheritable), so a process in the
//! job is the chat's as a fact, like a descendant, also after the shell has exited. The handle stays with the code
//! that owns it; the monitor asks it two things only: who is in the job now, and end the job.
//!
//! Depends on: `attribution` (`Inputs`), `types`. Called by: `registry` (a registration keeps its job),
//! `attribution` (members are facts), `stop` through `job_stop` (one stop ends exactly the job), vw-core-api (it wraps
//! the handle of the job it started, and lists what a shell left in it).
//! Invariants:
//! - Job membership is the only proof. No time window, no pid or start token equality decides who is in the job:
//!   the list is read from the job when asked, after the scan it is used with, and never kept.
//! - The scan only supplies what to show about a listed pid, and exclusions: a process of another user, this app, or
//!   one that started before the shell cannot be a member.
//! - Ending the job goes through the handle, never a numeric id: it touches only what is in the job at that moment,
//!   so a pid that was reused meanwhile is safe.

use std::fmt::Debug;
use std::io;
use std::sync::Arc;

use crate::attribution::Inputs;
use crate::registry::ProcessClass;
use crate::types::{ProcessInfo, ProcessRef, Snapshot};

/// What the owner of a Job Object lets the monitor ask of it.
pub trait JobHandle: Debug + Send + Sync {
    /// The pids of the processes in the job right now. `Some(empty)` when it holds none; `None` when that cannot be
    /// told (the OS did not answer): nothing may be concluded then, neither that it is empty nor who is in it.
    fn members(&self) -> Option<Vec<u32>>;

    /// Ends every process in the job at once, and only those.
    ///
    /// # Errors
    /// The OS error when the job could not be ended; nothing was ended then.
    fn terminate(&self) -> io::Result<()>;
}

/// A shared handle to a job, comparable by identity so the records that carry it stay comparable.
#[derive(Clone, Debug)]
pub struct JobRef(Arc<dyn JobHandle>);

impl JobRef {
    /// Wraps `job`.
    #[must_use]
    pub fn new(job: Arc<dyn JobHandle>) -> Self {
        Self(job)
    }

    /// See [`JobHandle::members`].
    #[must_use]
    pub fn members(&self) -> Option<Vec<u32>> {
        self.0.members()
    }

    /// See [`JobHandle::terminate`].
    pub(crate) fn terminate(&self) -> io::Result<()> {
        self.0.terminate()
    }
}

impl PartialEq for JobRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.0), Arc::as_ptr(&other.0))
    }
}

impl Eq for JobRef {}

/// The job a registered agent shell was started in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellJob {
    /// The registered shell.
    pub shell: ProcessRef,
    /// Its job.
    pub job: JobRef,
}

/// True when `info`, seen in the member list of the job of the shell `shell`, can be a member of it: alive, the same
/// user's, started no earlier than the shell (a process older than the shell was there before the job, so a pid in
/// the list that the scan shows as an older process is a stale pid), and neither the shell itself nor this app.
/// These only exclude; being in the job's list is what makes a process a member.
pub(crate) fn may_be_member(snapshot: &Snapshot, shell: ProcessRef, info: &ProcessInfo) -> bool {
    info.alive
        && info.pid != shell.pid
        && info.same_user == Some(true)
        && info.start.is_some_and(|start| start >= shell.start)
        && !snapshot.is_self_or_ancestor(info.pid)
}

/// One process left running in the job of a registered shell that is no longer in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftInJob {
    /// The registered shell.
    pub shell: ProcessRef,
    /// The process still running in its job.
    pub member: ProcessRef,
}

/// The live processes in the jobs of `session_id`'s registered agent shells that are gone: what the shells left
/// running. The job is asked now (after `snapshot` was taken). Nothing while the shell is still in its job (the
/// shell and its descendants are listed as the shell's own), and nothing for a job that cannot be asked.
#[must_use]
pub fn left_in_jobs(snapshot: &Snapshot, inputs: &Inputs, session_id: &str) -> Vec<LeftInJob> {
    let mut found = Vec::new();
    for own in inputs.own.iter().filter(|own| {
        own.class == ProcessClass::Agent && own.session_id.as_deref() == Some(session_id)
    }) {
        let Some(shell_job) = inputs.jobs.iter().find(|j| j.shell == own.process) else {
            continue;
        };
        let Some(pids) = shell_job.job.members() else {
            continue;
        };
        if pids.contains(&own.process.pid) {
            continue;
        }
        found.extend(
            pids.into_iter()
                .filter_map(|pid| snapshot.alive(pid))
                .filter(|info| may_be_member(snapshot, own.process, info))
                .filter_map(ProcessInfo::reference)
                .map(|member| LeftInJob {
                    shell: own.process,
                    member,
                }),
        );
    }
    found
}
