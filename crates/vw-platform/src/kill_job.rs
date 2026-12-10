//! Windows: runs a program in a job of its own that ends together with this process, so a stop of this process ends
//! every program the started one left behind.
//!
//! Why: Vibe stops a Git Bash command with `taskkill /F /T`, which follows the parent links of the process tree. When
//! bash forks (`sleep 90 && echo done`, `cd app && npm test`), MSYS starts the program as a new Windows process whose
//! parent has already exited, so the tree walk never reaches it and it runs on after Stop or the bash timeout. A job
//! with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` holds every process started inside it, whatever its parent; the only
//! handle to the job is this process's, so when this process ends (taskkill, or its own exit after the program
//! finished) Windows closes the handle and ends everything still in the job, as Vibe's process-group kill does on Linux
//! and macOS.
//!
//! The command line is passed on as written: only the program name is replaced by `program`, the rest of this
//! process's own command line (quotes and all) stays byte for byte, so the program parses exactly what Vibe wrote.
//!
//! The environment is this process's, except the names the caller leaves out (`vw-agent-tools` leaves out the server's
//! `GIT_REDIRECT_STDIN`, so a pipe an agent command writes into git keeps its content).
//!
//! Also [`terminate_job`]: ends the job of a `win32job::Job` through its held handle (the agent shells' jobs, which keep
//! kill-on-close off).
//!
//! Depends on: the `windows` crate (job objects, process creation), win32job (the `Job` `terminate_job` takes). Called by: `vw-agent-tools` (its `bash.exe` and
//! PowerShell modes).

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_MORE_DATA, ERROR_NO_MORE_FILES, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::Environment::GetCommandLineW;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    GetExitCodeProcess, INFINITE, OpenThread, PROCESS_INFORMATION, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOW, THREAD_SUSPEND_RESUME, TerminateProcess,
    WaitForSingleObject,
};
use windows::core::{HRESULT, PCWSTR, PWSTR};

/// The part of a Windows command line after the program name, by the rules the C runtime uses for `argv[0]`: a
/// quoted name runs to the next quote (no escapes in the name), an unquoted one to the first space or tab. Pure.
#[must_use]
pub fn after_program_name(line: &[u16]) -> &[u16] {
    const QUOTE: u16 = b'"' as u16;
    const SPACE: u16 = b' ' as u16;
    const TAB: u16 = b'\t' as u16;
    let end = if line.first() == Some(&QUOTE) {
        line[1..]
            .iter()
            .position(|&c| c == QUOTE)
            .map_or(line.len(), |i| i + 2)
    } else {
        line.iter()
            .position(|&c| c == SPACE || c == TAB)
            .unwrap_or(line.len())
    };
    &line[end..]
}

/// `program` quoted as a command line's program name, then `rest` as it was. Pure.
#[must_use]
pub fn command_line(program: &Path, rest: &[u16]) -> Vec<u16> {
    let mut line: Vec<u16> = Vec::with_capacity(rest.len() + 260);
    line.push(u16::from(b'"'));
    line.extend(program.as_os_str().encode_wide());
    line.push(u16::from(b'"'));
    line.extend_from_slice(rest);
    line.push(0);
    line
}

/// The environment `vars` without the names in `leave_out` (compared case-insensitively, as Windows compares names), as
/// a `CreateProcessW` Unicode block (`name=value` NUL-terminated each, then one more NUL), or `None` when no name in
/// `leave_out` is present (the child then inherits the environment unchanged). Order and every other entry (also the
/// hidden `=C:` drive folders) stay as given. Pure.
#[must_use]
pub fn environment_without(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    leave_out: &[&str],
) -> Option<Vec<u16>> {
    let left_out = |name: &OsStr| {
        leave_out
            .iter()
            .any(|out| name.to_string_lossy().eq_ignore_ascii_case(out))
    };
    let vars: Vec<(OsString, OsString)> = vars.into_iter().collect();
    if !vars.iter().any(|(name, _)| left_out(name)) {
        return None;
    }
    let mut block: Vec<u16> = Vec::new();
    for (name, value) in vars.iter().filter(|(name, _)| !left_out(name)) {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        // An empty block is two NULs.
        block.push(0);
    }
    block.push(0);
    Some(block)
}

/// Closes a handle when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful Win32 call in this module and is closed exactly once here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Creates a dedicated unnamed Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and no breakaway flags.
fn create_kill_on_close_job() -> io::Result<Owned> {
    // SAFETY: no attributes, no name: a new unnamed job only this process holds a handle to.
    let job = Owned(unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(io::Error::other)?);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `limits` is a valid JOBOBJECT_EXTENDED_LIMIT_INFORMATION and the size passed is its own.
    unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .map_err(io::Error::other)?,
        )
    }
    .map_err(io::Error::other)?;
    Ok(job)
}

/// A Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and no breakaway flags.
/// Dropping it closes the handle and ends every process still assigned to it.
pub struct ProcessJob(Owned);

// SAFETY: a Windows Job Object kernel handle is process-wide and safe to query, terminate, or close from any thread.
unsafe impl Send for ProcessJob {}
// SAFETY: a Windows Job Object kernel handle is safe to query or terminate across threads.
unsafe impl Sync for ProcessJob {}

impl ProcessJob {
    /// Terminates every process in this job and waits up to `timeout` until no assigned process remains.
    /// Returns `Ok(true)` when the job is confirmed empty, `Ok(false)` if any process remains after `timeout`.
    ///
    /// # Errors
    /// OS failure terminating or querying the job object.
    pub fn terminate_and_wait(&self, timeout: Duration) -> io::Result<bool> {
        // SAFETY: `self.0.0` is an owned Job Object handle valid for the lifetime of `&self`.
        unsafe { TerminateJobObject(self.0.0, 1) }.map_err(io::Error::other)?;
        let deadline = Instant::now() + timeout;
        loop {
            if self.is_empty()? {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Returns `true` when zero processes remain assigned to this job.
    ///
    /// # Errors
    /// OS failure querying the job object (other than `ERROR_MORE_DATA`, which means >1 process remains).
    pub fn is_empty(&self) -> io::Result<bool> {
        let mut list = JOBOBJECT_BASIC_PROCESS_ID_LIST::default();
        let size = u32::try_from(size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>())
            .map_err(io::Error::other)?;
        // SAFETY: `self.0.0` is an owned Job Object handle and `list` is a valid writable struct.
        let result = unsafe {
            QueryInformationJobObject(
                Some(self.0.0),
                JobObjectBasicProcessIdList,
                (&raw mut list).cast(),
                size,
                None,
            )
        };
        match result {
            Ok(()) => Ok(list.NumberOfAssignedProcesses == 0 && list.NumberOfProcessIdsInList == 0),
            Err(error) if error.code() == HRESULT::from_win32(ERROR_MORE_DATA.0) => Ok(false),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

/// Ends every process in `job` at once with `TerminateJobObject` on the handle `job` holds. The handle stays open and
/// owned by `job`, and the job's limits are not touched (a job without kill-on-close keeps that), so a program that
/// ends the job this way leaves every other handle to it, and every other job, as it was. Ending the job through a
/// handle that is closed is not the same: closing a handle ends the members only when it is the job's last one.
///
/// # Errors
/// The OS error when the job could not be ended; nothing was ended then.
pub fn terminate_job(job: &win32job::Job) -> io::Result<()> {
    // SAFETY: `job.handle()` is the job handle `job` owns and keeps open for the whole call (the borrow of `job`
    // outlives it); `TerminateJobObject` only reads the handle value and ends the processes in that job, it never
    // closes or frees it.
    unsafe { TerminateJobObject(HANDLE(job.handle() as *mut std::ffi::c_void), 1) }
        .map_err(io::Error::other)
}

fn resume_suspended_threads(pid: u32) -> io::Result<()> {
    // SAFETY: CreateToolhelp32Snapshot takes plain flags and returns an owned snapshot handle or an error.
    let snapshot =
        Owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }.map_err(io::Error::other)?);
    let mut entry = THREADENTRY32 {
        dwSize: u32::try_from(size_of::<THREADENTRY32>()).map_err(io::Error::other)?,
        ..Default::default()
    };
    // SAFETY: `snapshot.0` is a valid thread snapshot handle and `entry` has `dwSize` initialized.
    unsafe { Thread32First(snapshot.0, &raw mut entry) }.map_err(io::Error::other)?;
    let mut resumed = false;
    loop {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: `entry.th32ThreadID` is a thread id enumerated for `pid`; handle is closed on drop.
            let thread = Owned(
                unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) }
                    .map_err(io::Error::other)?,
            );
            // SAFETY: `thread.0` was opened with THREAD_SUSPEND_RESUME.
            let prev = unsafe { ResumeThread(thread.0) };
            if prev == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            if prev > 0 {
                resumed = true;
            }
        }
        // SAFETY: `snapshot.0` and `entry` are valid for iteration.
        match unsafe { Thread32Next(snapshot.0, &raw mut entry) } {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => break,
            Err(error) => return Err(io::Error::other(error)),
        }
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("suspended child thread not found"))
    }
}

/// Spawns `command` suspended inside a dedicated non-breakaway kill-on-close Job Object, assigns it before
/// any child code runs, and resumes it. On assignment or resume failure the suspended child is terminated.
///
/// # Errors
/// The job or the process could not be created, assigned, or resumed.
pub fn spawn_tokio_in_job(
    command: &mut tokio::process::Command,
) -> io::Result<(tokio::process::Child, ProcessJob)> {
    let job = create_kill_on_close_job()?;
    crate::process_command::set_creation_flags(
        command.as_std_mut(),
        CREATE_SUSPENDED.0 | CREATE_NEW_PROCESS_GROUP.0,
    );
    let mut child = command.spawn()?;
    let Some(raw_handle) = child.raw_handle() else {
        let _ = child.start_kill();
        return Err(io::Error::other("child process handle unavailable"));
    };
    let Some(pid) = child.id() else {
        let _ = child.start_kill();
        return Err(io::Error::other("child process id unavailable"));
    };
    let process_handle = HANDLE(raw_handle);
    // SAFETY: `job.0` is our newly created Job Object and `process_handle` is our live suspended child.
    if let Err(error) = unsafe { AssignProcessToJobObject(job.0, process_handle) } {
        // SAFETY: `process_handle` is our suspended child; it has never run.
        let _ = unsafe { TerminateProcess(process_handle, 1) };
        let _ = child.start_kill();
        return Err(io::Error::other(error));
    }
    if let Err(error) = resume_suspended_threads(pid) {
        // SAFETY: `job.0` contains only our suspended child.
        let _ = unsafe { TerminateJobObject(job.0, 1) };
        // SAFETY: `process_handle` is our child process handle.
        let _ = unsafe { TerminateProcess(process_handle, 1) };
        let _ = child.start_kill();
        return Err(error);
    }
    Ok((child, ProcessJob(job)))
}

/// Runs `program` with the rest of this process's command line in a new kill-on-close job, with this process's
/// standard handles and environment without the names in `leave_out`, waits for it and returns its exit code. Everything the program started that is still running
/// ends when it does (the job closes before this returns), and also when this process is ended while it waits.
///
/// # Errors
/// The job or the process could not be created, or the process could not be put in the job (it is ended then and
/// never runs).
pub fn run_in_kill_job(program: &Path, leave_out: &[&str]) -> io::Result<u32> {
    // SAFETY: GetCommandLineW returns this process's command line, valid and NUL-terminated for its whole life.
    let own = unsafe { GetCommandLineW() };
    // SAFETY: `own` is a valid NUL-terminated wide string (above).
    let own = unsafe { own.as_wide() };
    let mut line = command_line(program, after_program_name(own));
    let name: Vec<u16> = program
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let job = create_kill_on_close_job()?;

    let mut startup = STARTUPINFOW {
        cb: u32::try_from(size_of::<STARTUPINFOW>()).map_err(io::Error::other)?,
        dwFlags: STARTF_USESTDHANDLES,
        ..Default::default()
    };
    // SAFETY: GetStdHandle only reads this process's standard handles; a missing one is passed on as it is.
    unsafe {
        startup.hStdInput = GetStdHandle(STD_INPUT_HANDLE).unwrap_or_default();
        startup.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or_default();
        startup.hStdError = GetStdHandle(STD_ERROR_HANDLE).unwrap_or_default();
    }
    let mut started = PROCESS_INFORMATION::default();
    let environment = environment_without(std::env::vars_os(), leave_out);
    // Suspended until it is in the job, so nothing it starts can be outside it. Handles are inherited (the standard
    // handles Vibe gave this process); the working folder is this process's, the environment too unless a name in
    // `leave_out` is set (then the block above, without it).
    // SAFETY: `name` and `line` are NUL-terminated wide strings that outlive the call (`line` is mutable, as the call
    // requires); `environment`, when present, is a complete Unicode block (double NUL) that outlives the call;
    // `startup` and `started` are valid for writes.
    unsafe {
        CreateProcessW(
            PCWSTR(name.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            true,
            if environment.is_some() {
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT
            } else {
                CREATE_SUSPENDED
            },
            environment
                .as_ref()
                .map(|block| block.as_ptr().cast::<std::ffi::c_void>()),
            PCWSTR::null(),
            &raw const startup,
            &raw mut started,
        )
    }
    .map_err(io::Error::other)?;
    let process = Owned(started.hProcess);
    let thread = Owned(started.hThread);
    // SAFETY: both handles are the live job and the suspended process created above.
    if let Err(error) = unsafe { AssignProcessToJobObject(job.0, process.0) } {
        // SAFETY: the process is ours and still suspended: it never ran.
        let _ = unsafe { TerminateProcess(process.0, 1) };
        return Err(io::Error::other(error));
    }
    // SAFETY: the main thread of the process created above, suspended once by CREATE_SUSPENDED.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        // SAFETY: as above; the job also ends it when this process exits.
        let _ = unsafe { TerminateProcess(process.0, 1) };
        return Err(io::Error::last_os_error());
    }
    drop(thread);
    // SAFETY: a live process handle; INFINITE waits until it ends.
    if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
        return Err(io::Error::last_os_error());
    }
    let mut code = 0u32;
    // SAFETY: the process has ended; `code` is valid for the write.
    unsafe { GetExitCodeProcess(process.0, &raw mut code) }.map_err(io::Error::other)?;
    // Dropping the job here closes its only handle: whatever the program left running ends now, before the caller
    // exits with the program's own code.
    drop(job);
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn the_rest_of_the_command_line_is_kept_as_written() {
        assert_eq!(
            after_program_name(&wide(r#""C:\a b\bash.exe" -c "echo \"x\" && sleep 1""#)),
            wide(r#" -c "echo \"x\" && sleep 1""#)
        );
        assert_eq!(
            after_program_name(&wide(r"C:\shell\bash.exe -c 'a b'")),
            wide(r" -c 'a b'")
        );
        assert_eq!(after_program_name(&wide("bash.exe")), wide(""));
        assert_eq!(after_program_name(&wide("\"unterminated")), wide(""));
        assert_eq!(
            command_line(
                Path::new(r"C:\Program Files\Git\bin\bash.exe"),
                &wide(" -c ls")
            ),
            [
                wide(r#""C:\Program Files\Git\bin\bash.exe" -c ls"#),
                vec![0]
            ]
            .concat()
        );
    }

    #[test]
    fn a_left_out_name_is_dropped_in_any_spelling_and_the_rest_stays_in_order() {
        let vars = || {
            [
                ("=C:", r"C:\work"),
                ("Path", r"C:\bin"),
                ("git_redirect_stdin", "NUL"),
                ("TEMP", r"C:\t"),
            ]
            .into_iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        };
        assert_eq!(
            environment_without(vars(), &["GIT_REDIRECT_STDIN"]),
            Some([wide("=C:=C:\\work\0Path=C:\\bin\0TEMP=C:\\t\0"), vec![0]].concat())
        );
        assert_eq!(
            environment_without(vars(), &["NOT_SET"]),
            None,
            "nothing to leave out: inherited unchanged"
        );
        assert_eq!(
            environment_without(
                [(OsString::from("GIT_REDIRECT_STDIN"), OsString::from("NUL"))],
                &["GIT_REDIRECT_STDIN"]
            ),
            Some(vec![0, 0]),
            "an empty block is two NULs"
        );
    }
}

#[cfg(test)]
mod job_handle_tests {
    //! `terminate_job` ends a job through the handle that is held, whatever other handles the job has.
    use super::{Owned, terminate_job};
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};
    use win32job::{ExtendedLimitInfo, Job};
    use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows::Win32::System::Threading::GetCurrentProcess;

    fn ping() -> Child {
        Command::new("ping")
            .args(["-n", "300", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// A job with `limits`, holding a new `ping`, and a second handle to the same job (as a process that duplicated
    /// the handle would have). The returned guard closes the duplicate after the test.
    fn job_with_a_second_handle(limits: &ExtendedLimitInfo) -> (Job, Child, Owned) {
        let job = Job::create_with_limit_info(limits).unwrap();
        let child = ping();
        job.assign_process(child.as_raw_handle() as isize).unwrap();
        let mut second = HANDLE::default();
        // SAFETY: the source and target process are this process's own pseudo handle; the source handle is the job
        // handle `job` owns and keeps open for the call; `second` is valid for the write. `Owned` closes the new
        // handle after the test, so no handle is used after it is closed.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                HANDLE(job.handle() as *mut c_void),
                GetCurrentProcess(),
                &raw mut second,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        }
        .unwrap();
        (job, child, Owned(second))
    }

    fn ended_within(child: &mut Child, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn terminate_job_ends_every_member_while_another_handle_to_the_job_is_open() {
        let (job, mut child, _second) = job_with_a_second_handle(&ExtendedLimitInfo::new());
        terminate_job(&job).unwrap();
        let ended = ended_within(&mut child, Duration::from_secs(10));
        if !ended {
            let _ = child.kill();
        }
        let _ = child.wait();
        assert!(ended, "the member outlived TerminateJobObject");
        // The handle was kept: the job still answers, and has nothing left.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !job.query_process_id_list().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(job.query_process_id_list().unwrap(), Vec::<usize>::new());
    }

    #[test]
    fn dropping_one_handle_of_a_job_without_kill_on_close_ends_nothing() {
        let (job, mut child, _second) = job_with_a_second_handle(&ExtendedLimitInfo::new());
        drop(job);
        std::thread::sleep(Duration::from_millis(500));
        let runs = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            runs,
            "closing a handle must not end a job without kill-on-close"
        );
    }

    /// Why Stop calls `terminate_job` and does not close a kill-on-close handle: closing ends the members only when it
    /// is the job's last handle.
    #[test]
    fn closing_a_kill_on_close_handle_ends_nothing_while_another_handle_holds_the_job() {
        let mut limits = ExtendedLimitInfo::new();
        limits.limit_kill_on_job_close();
        let (job, mut child, _second) = job_with_a_second_handle(&limits);
        drop(job);
        std::thread::sleep(Duration::from_millis(500));
        let runs = child.try_wait().unwrap().is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            runs,
            "the second handle keeps the job, and its member, alive"
        );
    }
}
