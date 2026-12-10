//! The answer to `process_stop` for a process that had already exited: nothing is signalled, and the reply never
//! says "stopped" while something it left may still run.
//!
//! A shell the agent started runs in a process group of its own. When it exits, a program it started in the
//! background (`cmd &`) can keep running in that group, but nothing proves such a program is this chat's: a group
//! is not a durable owner (another chat's or the person's process in the same login session can join it, and once
//! it is empty its id can be reused). So the reply names what still runs in the group as NOT confirmed, with pid and
//! executable name only, and grants no authority over it: Stop refuses those pids as it did before.
//!
//! Depends on: vw-procmon (`Snapshot`, `ProcessRef`), `launches`, `session`. Called by: `process_lifecycle`
//! (`process_stop`). Read-only.
//! Invariants: only this chat's own record of the process leads here; the list shows pid and name of the person's
//! own processes only; a group whose id a live process holds now is not described.

use serde_json::{Value, json};
use vw_procmon::{ProcessInfo, ProcessRef, Snapshot};

/// The live programs in the group of the exited shell `shell` (Unix: the group id is the shell's pid). Empty while
/// a process holds that pid now (the shell itself, or a reuse of its pid).
fn left_in_group(snapshot: &Snapshot, shell: ProcessRef) -> Vec<&ProcessInfo> {
    if !cfg!(unix) || snapshot.alive(shell.pid).is_some() {
        return Vec::new();
    }
    snapshot
        .processes
        .values()
        .filter(|p| {
            p.alive
                && p.pgid == Some(shell.pid)
                && p.same_user == Some(true)
                && p.start.is_some_and(|start| start >= shell.start)
                && !snapshot.is_self_or_ancestor(p.pid)
        })
        .collect()
}

/// The reply for `shell`, which had already exited. `snapshot` is `None` when the OS tables could not be read.
pub(super) fn reply(shell: ProcessRef, snapshot: Option<&Snapshot>) -> Value {
    let Some(snapshot) = snapshot else {
        return json!({
            "pid": shell.pid,
            "stopped": false,
            "alreadyExited": true,
            "stillRunning": [],
            "Outcome": format!(
                "Process {} had already exited, so nothing was stopped. Vibe Work could not check whether programs it started still run.",
                shell.pid
            ),
        });
    };
    let left = left_in_group(snapshot, shell);
    if left.is_empty() {
        return json!({
            "pid": shell.pid,
            "stopped": true,
            "alreadyExited": true,
            "alsoStopped": [],
            "freedPorts": [],
            "stillRunning": [],
        });
    }
    let pids: Vec<u32> = left.iter().map(|p| p.pid).collect();
    let listed = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let (count, verb) = if pids.len() == 1 {
        (
            "1 other process".to_owned(),
            format!("still runs (pid {listed})"),
        )
    } else {
        (
            format!("{} other processes", pids.len()),
            format!("still run (pids {listed})"),
        )
    };
    json!({
        "pid": shell.pid,
        "stopped": false,
        "alreadyExited": true,
        "stillRunning": pids,
        "notConfirmed": left
            .iter()
            .map(|p| json!({"pid": p.pid, "name": p.exe_name()}))
            .collect::<Vec<_>>(),
        "Outcome": format!(
            "Process {} had already exited, so nothing was stopped. {count} in its process group {verb}. Vibe Work cannot confirm that they belong to this chat, so it did not signal them; tell the user instead of stopping them.",
            shell.pid
        ),
    })
}
