//! Folder-guard layout with the session roots used by Core's person-rule reader.
//! Depends on the authenticated hook wire and folder resolver; called before write-path checks.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::folders;
use crate::wire::{self, tools};

use super::{COPY_TIMEOUT, read_endpoint};

pub(super) fn build(
    payload: &Value,
    native_file_tool: bool,
) -> Result<Option<folders::Layout>, String> {
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty());
    let Some(cwd) = cwd else {
        return if native_file_tool {
            Err(folders::PROTECTED_IDENTITY_REASON.to_owned())
        } else {
            Ok(None)
        };
    };
    let Some(vibe_home) = std::env::var_os("VIBE_HOME").map(PathBuf::from) else {
        return if native_file_tool {
            Err(folders::PROTECTED_IDENTITY_REASON.to_owned())
        } else {
            Ok(None)
        };
    };
    let selected = std::env::var_os(folders::SELECTED_RUNTIME_ENV).map(PathBuf::from);
    let layout = folders::Layout::new_with_runtime(&vibe_home, Path::new(cwd), selected.as_deref())
        .map_err(|error| {
            eprintln!("folder check ChatFolders: {error}");
            folders::diagnostics::folder_resolution(&error)
        })?;
    Ok(Some(layout))
}

pub(super) fn with_rule_roots(
    layout: folders::Layout,
    payload: &Value,
    endpoint_file: &Path,
) -> Result<folders::Layout, String> {
    layout
        .with_rule_roots(&rule_roots(payload, endpoint_file)?)
        .map_err(|_| "Not run: Vibe Work could not check this chat's tool-rule roots.".to_owned())
}

pub(super) fn complete(
    layout: folders::Layout,
    payload: &Value,
    input: &Value,
    native_file_tool: bool,
    leaf: &str,
    access: folders::Access,
    endpoint_file: &Path,
) -> Result<folders::Layout, String> {
    if access == folders::Access::Read {
        return Ok(layout);
    }
    match with_rule_roots(layout.clone(), payload, endpoint_file) {
        Ok(layout) => Ok(layout),
        Err(_) if new_native_file(input, &layout, native_file_tool, leaf, endpoint_file) => {
            Ok(layout)
        }
        Err(reason) => Err(reason),
    }
}

fn rule_roots(payload: &Value, endpoint_file: &Path) -> Result<Vec<PathBuf>, String> {
    let unavailable =
        || "Not run: Vibe Work could not check this chat's tool-rule roots.".to_owned();
    let source = payload["session_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(unavailable)?;
    let args = json!({"sessionId":source, "parentSessionId":payload["parent_session_id"]});
    let answer = read_endpoint(endpoint_file)
        .and_then(|file| {
            wire::call(
                &file.endpoint,
                &file.credential,
                tools::RULE_ROOTS,
                args,
                COPY_TIMEOUT,
            )
        })
        .map_err(|_| unavailable())?;
    answer["roots"]
        .as_array()
        .ok_or_else(unavailable)?
        .iter()
        .map(|root| root.as_str().map(PathBuf::from).ok_or_else(unavailable))
        .collect()
}

pub(super) fn path_refusal(
    layout: &folders::Layout,
    input: &Value,
    access: folders::Access,
    leaf: &str,
    permits: &folders::Permits<'_>,
) -> Option<String> {
    folders::check_tool_input(layout, input, access, permits).or_else(|| {
        if !folders::SHELL_TOOLS.contains(&leaf) {
            return None;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        input
            .get("command")
            .and_then(Value::as_str)
            .and_then(|command| {
                let shell = session_shell(
                    cfg!(windows),
                    leaf,
                    |key| std::env::var(key).ok(),
                    Path::is_file,
                );
                folders::check_command(shell, layout, command, home.as_deref(), permits)
            })
    })
}

/// Vibe 3.1.5 and 3.2.1 invoke Windows PowerShell under `file_system.bash` (leaf `bash`).
/// Select `powershell` when the host pinned PowerShell or when no real Git Bash exists on `PATH`.
fn session_shell(
    windows: bool,
    leaf: &str,
    var: impl Fn(&str) -> Option<String>,
    is_file: impl Fn(&Path) -> bool,
) -> &str {
    if !windows || leaf != "bash" {
        return leaf;
    }
    if var(crate::git_bash::ENV_REAL).is_some_and(|value| !value.is_empty()) {
        return "bash";
    }
    if var(crate::powershell::ENV_REAL).is_some_and(|value| !value.is_empty()) {
        return "powershell";
    }
    if crate::shell_find::git_bash(var, is_file).is_some() {
        "bash"
    } else {
        "powershell"
    }
}

#[cfg(any(unix, windows))]
pub(super) fn new_native_file(
    input: &Value,
    layout: &folders::Layout,
    native: bool,
    leaf: &str,
    endpoint_file: &Path,
) -> bool {
    // The standalone folder-guard fixture has no Core; the shipped strict hook's receipt guard
    // still refuses every call when this file is absent. A malformed live reply stays fail closed.
    std::fs::metadata(endpoint_file)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        && native
        && matches!(leaf, "write_file" | "edit" | "search_replace")
        && ["filePath", "file_path", "path"]
            .iter()
            .find_map(|key| input.get(*key).and_then(Value::as_str))
            .is_some_and(|name| {
                let path = Path::new(name);
                let path = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    layout.cwd.join(path)
                };
                std::fs::symlink_metadata(path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            })
}

#[cfg(not(any(unix, windows)))]
pub(super) fn new_native_file(_: &Value, _: &folders::Layout, _: bool, _: &str, _: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::session_shell;
    use std::path::Path;

    #[test]
    fn windows_bash_leaf_follows_session_shell_and_unix_keeps_bash() {
        let no_files = |_: &Path| false;
        let git_bash = Path::new("C:/Program Files/Git/bin/bash.exe");
        let has_git_bash = |path: &Path| path == git_bash;
        let path_with_git_bash = |key: &str| {
            (key == "PATH").then(|| "C:/Program Files/Git/bin;C:/Windows/System32".to_owned())
        };
        let empty_env = |_: &str| None;

        // Unix never treats file_system.bash as PowerShell even with VW_POWERSHELL set.
        assert_eq!(
            session_shell(
                false,
                "bash",
                |key| (key == crate::powershell::ENV_REAL).then(|| "/usr/bin/pwsh".to_owned()),
                no_files,
            ),
            "bash"
        );

        // Windows with VW_POWERSHELL set (no VW_GIT_BASH) chooses PowerShell even if Git Bash exists.
        assert_eq!(
            session_shell(
                true,
                "bash",
                |key| match key {
                    crate::powershell::ENV_REAL => Some("pwsh.exe".to_owned()),
                    "PATH" => Some("C:/Program Files/Git/bin".to_owned()),
                    _ => None,
                },
                has_git_bash,
            ),
            "powershell"
        );

        // Windows with VW_GIT_BASH set stays bash.
        assert_eq!(
            session_shell(
                true,
                "bash",
                |key| (key == crate::git_bash::ENV_REAL).then(|| git_bash.display().to_string()),
                has_git_bash,
            ),
            "bash"
        );

        // Shared CLI without VW_* env vars: follows Git Bash discovery on PATH.
        assert_eq!(
            session_shell(true, "bash", path_with_git_bash, has_git_bash),
            "bash"
        );
        assert_eq!(
            session_shell(true, "bash", empty_env, no_files),
            "powershell"
        );

        // Explicit shell tool names stay unchanged.
        assert_eq!(
            session_shell(true, "powershell", empty_env, no_files),
            "powershell"
        );
        assert_eq!(
            session_shell(true, "windows_shell", empty_env, no_files),
            "windows_shell"
        );
    }
}
