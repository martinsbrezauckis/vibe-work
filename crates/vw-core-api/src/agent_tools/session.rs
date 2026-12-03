//! Small shared pieces of the agent tools: a session's folders, the "inside the chat folder" check, owner
//! names for refusals, URLs of listeners and the ports of a process tree.
//!
//! Depends on: vw-procmon, `core::Shared`, `processes` (session contexts), `names`. Called by: `tools`,
//! `start`, `killcheck`.
//! Invariant: owner texts name a session by its title, preview or untitled-session label and another app by its OS executable name only.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use vw_procmon::{Owner, ProcessRef, Snapshot, StopRefusal, normalize};

use crate::core::Shared;

/// The session's folders (cwd first, then workspace roots), canonicalized in their everyday spelling (Windows:
/// `C:\x`, not `\\?\C:\x`: the agent reads them in `processes_list`, and the File tab refuses a verbatim path the
/// agent repeats in the chat).
/// Errors when the session is not loaded or has none.
pub(crate) fn folders(shared: &Shared, session_id: &str) -> Result<Vec<PathBuf>, String> {
    if let Some(view) = shared.store.view(session_id) {
        crate::session_folders::check(&shared.instructions.own_home, &view.state, None).map_err(
            |reason| {
                crate::guard_refusals::record(
                    shared,
                    session_id,
                    crate::GuardKind::Folder,
                    crate::guard_refusals::step(shared, session_id, None),
                    &reason,
                )
            },
        )?;
    }
    let contexts = crate::processes::contexts(&shared.store);
    let Some(context) = contexts.into_iter().find(|c| c.session_id == session_id) else {
        return Err("this chat is not open in Vibe Work right now".to_owned());
    };
    let folders: Vec<PathBuf> = context
        .folders
        .iter()
        .map(|f| vw_platform::canonical_plain(f).unwrap_or_else(|_| f.clone()))
        .collect();
    if folders.is_empty() {
        return Err("this chat has no folder".to_owned());
    }
    if let Some(runtime) = shared.supervisor.selected_vibe_environment() {
        for folder in &folders {
            let real = vw_agent_tools::folders::resolve(folder).map_err(|e| {
                format!("Not run: Vibe Work could not verify this chat folder: {e}")
            })?;
            if normalize(&real).starts_with(normalize(&runtime)) {
                return Err("Not run: the selected Vibe installation is private to Vibe Work. Choose a different chat folder.".to_owned());
            }
        }
    }
    Ok(folders)
}

/// A folder the core itself writes (preview downloads, the handbook) must not lie inside the selected Vibe
/// installation: no native hook sees these writes, and the core read policy no longer lists that installation.
pub(crate) fn selected_runtime_write_check(shared: &Shared, target: &Path) -> Result<(), String> {
    let Some(runtime) = shared.supervisor.selected_vibe_environment() else {
        return Ok(());
    };
    let real = vw_agent_tools::folders::resolve(target)
        .map_err(|e| format!("Not run: Vibe Work could not verify this folder: {e}"))?;
    if normalize(&real).starts_with(normalize(&runtime)) {
        return Err("Not run: the selected Vibe installation is private to Vibe Work. Choose a different folder.".to_owned());
    }
    Ok(())
}

/// `path` (relative to the first folder, or absolute) resolved and checked to lie inside one of `folders`.
pub(crate) fn inside(folders: &[PathBuf], path: Option<&str>) -> Result<PathBuf, String> {
    let Some(first) = folders.first() else {
        return Err("this chat has no folder".to_owned());
    };
    let Some(path) = path.filter(|p| !p.trim().is_empty()) else {
        return Ok(first.clone());
    };
    let joined = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        first.join(path)
    };
    // The everyday spelling: this is the `cwd` the agent reads back (and the started program's working folder).
    let resolved = vw_platform::canonical_plain(&joined)
        .map_err(|_| format!("folder {path} does not exist"))?;
    if !resolved.is_dir() {
        return Err(format!("{path} is not a folder"));
    }
    let candidate = normalize(&resolved);
    if folders.iter().any(|f| candidate.starts_with(normalize(f))) {
        Ok(resolved)
    } else {
        Err(format!(
            "folder {path} is outside this chat's folder. Choose a folder inside it"
        ))
    }
}

/// Another chat's visible name for refusals (the kill guard's reasons, port and preview owners), which the person
/// reads in a dialog and the agent in its refusal: the vocabulary's "chat" (a "session" in the kill guard could also be
/// read as the OS process session it reasons about). Always says "another" (chat titles can look alike, so the agent
/// needs an unambiguous owner).
pub(crate) fn chat_name(shared: &Shared, session_id: &str) -> String {
    let title = shared.names.display_title(&shared.store, session_id);
    format!("another chat ('{title}')")
}

/// "another chat ('Shop')" / "another app (node)" / "another app".
pub(crate) fn owner_text(shared: &Shared, owner: &Owner) -> String {
    match owner {
        Owner::Session { session_id } => chat_name(shared, session_id),
        Owner::OtherApp {
            name: Some(name), ..
        } => format!("another app ({name})"),
        Owner::OtherApp { name: None, .. } => "another app".to_owned(),
    }
}

/// A refusal of the monitor's safe stop, in words the agent can act on.
pub(crate) fn refusal_text(shared: &Shared, refusal: &StopRefusal) -> String {
    match refusal {
        StopRefusal::NotThisSession { pid, owner } => format!(
            "pid {pid} belongs to {}; it was not stopped",
            owner_text(shared, owner)
        ),
        StopRefusal::NotProven { pid, .. } => format!(
            "pid {pid} was not started by this chat or one of its terminals, so it \
             was not stopped. Use this chat's controls to stop its own background programs"
        ),
        other => format!("{other}; it was not stopped"),
    }
}

/// `http://127.0.0.1:<port>/` for a wildcard or IPv4 loopback listener, `http://[::1]:<port>/` for IPv6.
pub(crate) fn url(address: IpAddr, port: u16) -> String {
    match address {
        IpAddr::V6(v6) if v6.is_loopback() => format!("http://[::1]:{port}/"),
        IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() => {
            format!("http://{v4}:{port}/")
        }
        _ => format!("http://127.0.0.1:{port}/"),
    }
}

/// The listening ports (with their address) of `root` and its start-consistent descendants.
pub(crate) fn tree_listeners(snapshot: &Snapshot, root: ProcessRef) -> Vec<(IpAddr, u16)> {
    let mut found: Vec<(IpAddr, u16)> = snapshot
        .listeners
        .iter()
        .filter(|l| {
            l.pid
                .is_some_and(|pid| pid == root.pid || snapshot.descends_from(pid, root))
        })
        .map(|l| (l.address, l.port))
        .collect();
    found.sort_by_key(|(_, p)| *p);
    found.dedup_by_key(|(_, p)| *p);
    found
}

/// True when the process is alive with the same start token.
pub(crate) fn alive(snapshot: &Snapshot, process: ProcessRef) -> bool {
    snapshot
        .alive(process.pid)
        .is_some_and(|p| p.start == Some(process.start))
}

/// Apply the same app-configuration path rules to commands the core starts without Vibe's bash hook.
pub(crate) fn check_config_command(
    shared: &Shared,
    cwd: &Path,
    command: &str,
) -> Result<(), String> {
    let selected = shared.supervisor.selected_vibe_environment();
    let layout = vw_agent_tools::folders::Layout::new_with_runtime(
        &shared.instructions.own_home,
        cwd,
        selected.as_deref(),
    )
    .map_err(|e| e.to_string())?;
    if selected.is_some()
        && let Some(reason) = layout.check(
            cwd,
            cwd,
            vw_agent_tools::folders::Access::Context,
            &|_, _| Ok(()),
        )
    {
        return Err(reason);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let shell = if cfg!(windows) { "powershell" } else { "bash" };
    match vw_agent_tools::folders::check_command(
        shell,
        &layout,
        command,
        home.as_deref(),
        &|_, _| Ok(()),
    ) {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

#[cfg(all(test, unix))]
mod selected_runtime_tests {
    use super::*;

    #[tokio::test]
    async fn selected_external_vibe_environment_cannot_be_an_mcp_output_folder() {
        let f = crate::feature_test_core::Fixture::with_selected_vibe().await;
        let runtime = f.root.join("external/vibe-env");
        f.load("inside", &runtime, &[], false);
        let error = folders(&f.core.shared, "inside").unwrap_err();
        assert!(error.contains("selected Vibe installation"), "{error}");
        f.finish().await;
    }

    #[tokio::test]
    async fn selected_external_vibe_environment_is_denied_to_mcp_commands() {
        let f = crate::feature_test_core::Fixture::with_selected_vibe().await;
        let runtime = f.root.join("external/vibe-env");
        let command = format!("cat {}", runtime.join("pyvenv.cfg").display());
        let error = check_config_command(&f.core.shared, &f.root, &command).unwrap_err();
        assert!(error.contains("selected Vibe installation"), "{error}");
        let error = check_config_command(&f.core.shared, &runtime, "pwd").unwrap_err();
        assert!(error.contains("selected Vibe installation"), "{error}");
        f.finish().await;
    }
}
