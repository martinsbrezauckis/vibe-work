//! Windows: the Job Object an agent shell is put in right after it starts, so what the shell started stays the
//! chat's after the shell itself has exited.
//!
//! Why: a Windows process keeps no parent once its parent has exited, so a program the shell started in the
//! background (`Start-Process server.exe; exit`) is no longer the shell's descendant and the process list and Stop
//! lose it. A job holds every process started inside it whatever its parent: the shell and everything it starts
//! (also the grandchildren of an exited middle process) are members until they end, and no process can join the job
//! from outside (it is unnamed and its handle is not inheritable).
//!
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` stays OFF, always: an agent process outlives Vibe Work by design, so closing
//! the handle (the app quits) ends nothing. Only [`AgentJob::terminate`] ends the members, and it is the one call the
//! monitor's Stop makes: `TerminateJobObject` on the handle held here (`vw_platform::kill_job::terminate_job`), which
//! ends exactly this job whatever other handles it has, keeps the handle, and returns the OS error. Closing a handle
//! would end the members only if it were the job's last one, so it is never used to end anything.
//!
//! No `unsafe` here: `win32job` is the safe wrapper the terminal containment already uses (`vw-terminal`); the one
//! unsafe call (`TerminateJobObject`) is in `vw-platform`, the crate that may have it.
//!
//! Known limit (the same as the terminal's, `vw-terminal` `contain/windows.rs`): the shell is assigned right after
//! `CreateProcessW` returns, not before its first instruction (`CREATE_SUSPENDED` would need an `unsafe` resume). A
//! process the shell starts in that window, before PowerShell has even loaded, would be outside the job; PowerShell
//! needs far longer than the assignment to reach its first command.
//!
//! Depends on: win32job (Windows only), vw-platform (`kill_job::terminate_job`). Called by: `spawn` (`start`), vw-core-api
//! (`agent_tools::start` registers the job, the process monitor lists and ends it through it).

use std::io;

#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use win32job::Job;

/// The job of one agent shell. The handle is kept for as long as the core tracks the shell; dropping this value closes
/// it, which ends nothing (kill-on-close is off), and [`AgentJob::terminate`] ends the members and keeps it.
#[cfg(windows)]
#[derive(Debug)]
pub struct AgentJob {
    job: Job,
}

/// The job of one agent shell exists on Windows only: there is no value of this type elsewhere.
#[cfg(not(windows))]
#[derive(Debug)]
pub enum AgentJob {}

#[cfg(windows)]
impl AgentJob {
    /// A new job holding `child` (assigned by its process handle, which the caller keeps owning).
    ///
    /// # Errors
    /// The job could not be created, or `child` could not be put in it (it already ended, or a job it is in
    /// refuses a nested one). The shell then runs as before, without a job.
    pub(crate) fn assign(child: &std::process::Child) -> io::Result<Self> {
        let job = Job::create().map_err(io::Error::other)?;
        // A pointer-sized handle value, used only during this call; the child owns the handle.
        job.assign_process(child.as_raw_handle() as isize)
            .map_err(io::Error::other)?;
        Ok(Self { job })
    }

    /// The pids of the processes in the job right now (the shell too while it runs). `Some(empty)` once the job is
    /// empty; `None` when the OS would not say (more processes than one answer holds, or an error): then nothing may
    /// be concluded about the job.
    #[must_use]
    pub fn members(&self) -> Option<Vec<u32>> {
        self.job.query_process_id_list().ok().map(|ids| {
            ids.into_iter()
                .filter_map(|id| u32::try_from(id).ok())
                .collect()
        })
    }

    /// Ends every process in the job at once with `TerminateJobObject` on the held handle, and only those: nothing
    /// outside the job is touched, and the job keeps its handle and its limits (kill-on-close stays off).
    ///
    /// # Errors
    /// The OS error when the job could not be ended; nothing was ended then.
    pub fn terminate(&self) -> io::Result<()> {
        vw_platform::kill_job::terminate_job(&self.job)
    }
}

#[cfg(not(windows))]
impl AgentJob {
    /// See the Windows implementation; no value of this type exists here.
    #[must_use]
    pub fn members(&self) -> Option<Vec<u32>> {
        match *self {}
    }

    /// See the Windows implementation; no value of this type exists here.
    ///
    /// # Errors
    /// Never: no value of this type exists here.
    pub fn terminate(&self) -> io::Result<()> {
        match *self {}
    }
}

#[cfg(all(test, windows))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::AgentJob;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    use win32job::Job;

    fn ping() -> Child {
        Command::new("ping")
            .args(["-n", "300", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn wait_for_exit(child: &mut Child) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// The app can itself run in a job (a launcher, a task scheduler): nested jobs make that no obstacle.
    #[test]
    fn a_process_already_in_a_job_can_be_put_in_a_job_of_ours_and_the_job_ends_it() {
        let mut child = ping();
        let outer = Job::create().unwrap();
        outer
            .assign_process(child.as_raw_handle() as isize)
            .unwrap();
        let inner = AgentJob::assign(&child).expect("a nested job is accepted");
        assert!(inner.members().unwrap().contains(&child.id()));
        inner.terminate().unwrap();
        let ended = wait_for_exit(&mut child);
        if !ended {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(ended, "ending the job ended its member");
        assert_eq!(inner.members(), Some(Vec::new()));
        inner.terminate().unwrap();
    }

    /// A process that cannot be assigned (it already ended) gives an error, never a panic: the start goes on without
    /// a job.
    #[test]
    fn a_process_that_cannot_be_assigned_gives_an_error() {
        let mut child = ping();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(AgentJob::assign(&child).is_err());
    }

    /// Dropping the job (the app quits) ends nothing: an agent process outlives Vibe Work by design.
    #[test]
    fn dropping_the_job_does_not_end_its_members() {
        let mut child = ping();
        let job = AgentJob::assign(&child).unwrap();
        assert!(job.members().unwrap().contains(&child.id()));
        drop(job);
        std::thread::sleep(Duration::from_millis(500));
        let still_runs = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        let _ = child.wait();
        assert!(still_runs, "closing the handle must not end the process");
    }
}
