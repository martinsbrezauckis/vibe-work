//! What the Stop code reads about processes, behind one door: the operating system, or a test's script. The server's
//! identity proves a hook's turn, and the state of the process that ran a stopped turn decides whether its denied
//! turns may be forgotten. A reading that cannot tell "gone" from "unreadable" never counts as gone.
use super::Shared;
use vw_procmon::{ProcessRef, ProcessState};

/// A test's stand-in for the operating system: no test has a running Vibe server.
#[cfg(test)]
#[derive(Clone)]
pub(super) struct Script {
    /// The Vibe server: its pid, its identity, and the managed hook guard is installed.
    pub server: Option<ProcessRef>,
    /// What the system says about a recorded process when the Stop code asks whether to forget its turns.
    pub state: fn(ProcessRef) -> ProcessState,
}

#[cfg(test)]
fn script(shared: &Shared) -> Option<Script> {
    shared.stops.script.lock().ok()?.clone()
}

/// The pid of Vibe's server, when one runs.
pub(super) fn server_pid(shared: &Shared) -> Option<u32> {
    #[cfg(test)]
    if let Some(script) = script(shared) {
        return script.server.map(|server| server.pid);
    }
    shared.supervisor.server_pid()
}

/// Whether the managed hook guard (the only writer of `vw_hook_turn`) is installed on the running server.
pub(super) fn guard_installed(shared: &Shared) -> bool {
    #[cfg(test)]
    if let Some(script) = script(shared) {
        return script.server.is_some();
    }
    shared.supervisor.mcp_refresh_guard_installed()
}

/// The identity (pid and start token) of `pid` now; `None` is "gone or unreadable", which callers must not read as
/// "gone".
pub(super) fn identity(shared: &Shared, pid: u32) -> Option<ProcessRef> {
    #[cfg(test)]
    if let Some(script) = script(shared) {
        return script.server.filter(|server| server.pid == pid);
    }
    let _ = shared;
    vw_procmon::identity(pid)
}

/// What the system says about a recorded process now.
pub(super) fn state(shared: &Shared, process: ProcessRef) -> ProcessState {
    #[cfg(test)]
    if let Some(script) = script(shared) {
        return (script.state)(process);
    }
    let _ = shared;
    vw_procmon::state(process)
}
