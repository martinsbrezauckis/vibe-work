//! Commands started by the GUI have no Windows console window. Std, Tokio and job-wrapped builders share flags.
//! Depends on process-wrap/Tokio; called by app services and probes. Extra job/detachment flags remain additive.
use process_wrap::tokio::CommandWrap;
use std::{ffi::OsStr, process::Command};

/// A standard command that cannot flash a console when started by the desktop app.
pub fn hidden(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    set_creation_flags(&mut command, 0);
    command
}

/// The Tokio equivalent of [`hidden`].
pub fn hidden_tokio(program: impl AsRef<OsStr>) -> tokio::process::Command {
    hidden(program).into()
}

/// Linux: the child becomes a child subreaper before it runs its program, so every descendant that is
/// orphaned below it (a double-forked helper) is re-parented to it instead of to init and stays in its process
/// tree until it dies. The setting is not inherited by the child's own children and survives `exec`.
/// Returns whether containment applies on this system; macOS and other Unix have no subreaper, Windows uses a
/// job object instead, so there it returns `false` and the command is left untouched.
#[allow(
    unsafe_code,
    reason = "prctl(PR_SET_CHILD_SUBREAPER) is async-signal-safe and runs in the forked child just before exec"
)]
pub fn set_child_subreaper_on_exec(command: &mut tokio::process::Command) -> bool {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: the closure only calls prctl and builds an OS error; no allocation, locks or parent state.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1_u64, 0_u64, 0_u64, 0_u64) == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        true
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = command;
        false
    }
}

/// A hidden command whose flags survive process-wrap's suspended job assignment.
pub fn hidden_wrap(
    program: impl AsRef<OsStr>,
    init: impl FnOnce(&mut tokio::process::Command),
) -> CommandWrap {
    let mut command = hidden_tokio(program);
    init(&mut command);
    let command = CommandWrap::from(command);
    #[cfg(windows)]
    let command = {
        let mut command = command;
        command.wrap(process_wrap::tokio::CreationFlags(
            windows::Win32::System::Threading::PROCESS_CREATION_FLAGS(hidden_flags(0)),
        ));
        command
    };
    command
}

/// Apply extra Windows creation flags while retaining the no-console rule. Other systems ignore the flags.
pub fn set_creation_flags(command: &mut Command, extra_flags: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(hidden_flags(extra_flags));
    }
    #[cfg(not(windows))]
    let _ = (command, extra_flags);
}

/// Windows: makes this process, and every program it starts (they inherit the mode), fail with a status code instead of
/// showing a system error box when a DLL a program needs is missing or a drive is unreadable. Without it a person's
/// normal start (Explorer, the Start menu) gives each child that cannot load its DLLs a blocking "System Error" box: the
/// child neither runs nor exits, so the install check reads it as starting and the agent's tool server hangs behind a new
/// box every few seconds. Microsoft's guidance is that every application sets `SEM_FAILCRITICALERRORS` at
/// startup. Called first in the app's `main`. Other systems: nothing to do.
#[allow(unsafe_code)]
pub fn fail_without_error_boxes() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Diagnostics::Debug::{
            GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetErrorMode,
            THREAD_ERROR_MODE,
        };
        // SAFETY: both calls only read or set this process's error mode flags.
        unsafe {
            SetErrorMode(
                THREAD_ERROR_MODE(GetErrorMode()) | SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX,
            );
        }
    }
}

#[cfg(windows)]
fn hidden_flags(extra_flags: u32) -> u32 {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    extra_flags | CREATE_NO_WINDOW
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    #[allow(unsafe_code)]
    fn error_boxes_are_off_for_this_process_and_its_children() {
        use windows::Win32::System::Diagnostics::Debug::{
            GetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX,
        };
        fail_without_error_boxes();
        // SAFETY: reads this process's error mode.
        let mode = unsafe { GetErrorMode() };
        let wanted = (SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX).0;
        assert_eq!(mode & wanted, wanted);
    }
    #[test]
    fn extra_flags_keep_no_window_and_job_wrappers_use_the_same_flags() {
        assert_eq!(hidden_flags(0x0000_0200 | 0x0100_0000), 0x0900_0200);
        let command = hidden_wrap("cmd", |_| {});
        let flags = command
            .get_wrap::<process_wrap::tokio::CreationFlags>()
            .unwrap();
        assert_eq!(flags.0.0, hidden_flags(0));
    }
}
