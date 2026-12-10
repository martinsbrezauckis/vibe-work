//! Prepares the app-owned startup file for agent Bash commands. Depends on std and config; called by the
//! launcher and environment builder. Only non-interactive child shells source this file.
//! The file also removes Vibe Work's service tokens (`MISTRAL_API_KEY`, the proxy token, and `VW_MCP_TOKEN`) from the
//! shell: Vibe starts each agent command with a copy of the server's environment, and only the server needs them.
//! This file reaches only a bash; the launcher's command-environment guard (`vibe_command_env_guard.py`) removes them
//! where Vibe starts the command, whatever shell it picked. A command that reads `/proc/<server pid>/environ` or runs
//! `ps eww` as the same user can still reach them: this is no isolation from same-user processes (the sandbox is a
//! later step).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// The startup file. `GIT_REDIRECT_STDIN` (`vw_agent_tools::agent_env::GIT_STDIN_VAR`): the Windows server environment
/// sets it to `NUL` against the Vibe 3.1.1 git start-up hang (`env::platform_vars`); with it, git would read an empty
/// input instead of a pipe the agent writes into it (`printf x | git hash-object --stdin`). Unset everywhere: no
/// effect where it is not set.
const STARTUP: &str = "# Agent command shells must report failures anywhere in a pipeline.\nset -o pipefail\n\
# The server's GIT_REDIRECT_STDIN=NUL (Windows) must not empty input the command pipes into git.\n\
unset GIT_REDIRECT_STDIN\n";

/// The startup file's text: [`STARTUP`], then the removal of Vibe Work's service tokens. The server holds them and Vibe
/// copies its whole environment into every agent command, which has no use for them.
fn startup_text() -> String {
    format!(
        "{STARTUP}# Vibe Work's service tokens belong to the server, not to the commands it runs.\nunset {}\n",
        vw_agent_tools::agent_env::SERVICE_TOKEN_VARS.join(" ")
    )
}

pub(crate) fn path(home: &Path) -> PathBuf {
    home.join("agent-shell.bash")
}

pub(crate) fn prepare(home: &Path) -> Result<(), crate::config::SupervisorError> {
    write(home).map_err(|source| crate::config::SupervisorError::ShellStartup {
        path: path(home),
        source,
    })
}

fn write(home: &Path) -> std::io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    std::fs::create_dir_all(home)?;
    let temp = home.join(format!(
        ".agent-shell-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        file.write_all(startup_text().as_bytes())?;
        drop(file);
        // Replace the directory entry without following a planted startup-file symlink.
        std::fs::rename(&temp, path(home))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder for one test (removed at the end).
    fn scratch(case: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("vw-shell-env-{case}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_startup_file_removes_the_servers_git_stdin_redirect() {
        let home = scratch("unset");
        prepare(&home).unwrap();
        let text = std::fs::read_to_string(path(&home)).unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        assert!(text.contains("set -o pipefail\n"));
        assert!(
            text.lines()
                .any(|line| line == format!("unset {}", vw_agent_tools::agent_env::GIT_STDIN_VAR)),
            "startup file:\n{text}"
        );
    }

    #[test]
    fn the_names_the_shell_drops_are_the_ones_the_server_gets() {
        assert_eq!(
            vw_agent_tools::agent_env::SERVICE_TOKEN_VARS,
            [crate::env::API_KEY_VAR, crate::env::MCP_TOKEN_VAR]
        );
    }

    /// Vibe starts each agent command with a copy of the server's whole environment (`vibe/core/utils/shell.py`
    /// `_shell_environment`, `{**os.environ}`), and the server carries Vibe Work's service tokens: the proxy token as
    /// `MISTRAL_API_KEY` and the MCP forwarder token. An ordinary command must not read them, in the shell or in a
    /// program or `sh` it starts. The control run without the start-up file proves the environment carried them.
    #[cfg(unix)]
    #[test]
    fn an_agent_bash_command_cannot_read_the_service_tokens() {
        const KEY: &str = "vw-test-proxy-token-0123456789abcdef";
        const MCP: &str = "vw-test-mcp-token-fedcba9876543210";
        let home = scratch("tokens");
        prepare(&home).unwrap();
        let key = crate::env::ApiKey::new(KEY);
        let mcp = crate::env::ApiKey::new(MCP);
        let env = crate::env::build_env(&crate::env::EnvPlan {
            parent: Vec::new(),
            extra: &[],
            vibe_home: &home,
            home: Some(&home),
            key: Some(&key),
            mcp_token: Some(&mcp),
        })
        .unwrap();
        let probe = "printf '%s|%s|' \"${MISTRAL_API_KEY-unset}\" \"${VW_MCP_TOKEN-unset}\"; \
                     sh -c 'printf \"%s|%s\" \"${MISTRAL_API_KEY-unset}\" \"${VW_MCP_TOKEN-unset}\"'";
        let run = |env: Vec<(std::ffi::OsString, std::ffi::OsString)>| {
            let out = std::process::Command::new("/bin/bash")
                .args(["-c", probe])
                .env_clear()
                .envs(env)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let without_startup: Vec<_> = env
            .iter()
            .filter(|(name, _)| name != "BASH_ENV")
            .cloned()
            .collect();
        let control = run(without_startup);
        let seen = run(env);
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(control, format!("{KEY}|{MCP}|{KEY}|{MCP}"), "control run");
        assert_eq!(seen, "unset|unset|unset|unset");
    }

    /// The same as Vibe runs an agent command (`<bash> -c <command>`): the variable the server has is gone.
    #[cfg(unix)]
    #[test]
    fn an_agent_bash_command_no_longer_sees_it() {
        assert_agent_bash("bash", std::env::vars_os().collect());
    }

    #[cfg(unix)]
    #[test]
    fn an_ssh_test_runner_does_not_change_agent_shell_startup() {
        for name in ["SSH_CLIENT", "SSH2_CLIENT"] {
            assert_agent_bash(
                name,
                vec![
                    (name.into(), "127.0.0.1 1000 22".into()),
                    ("SHLVL".into(), "0".into()),
                ],
            );
        }
    }

    #[cfg(unix)]
    fn assert_agent_bash(case: &str, parent: Vec<(std::ffi::OsString, std::ffi::OsString)>) {
        let home = scratch(case);
        prepare(&home).unwrap();
        let env = crate::env::build_env(&crate::env::EnvPlan {
            parent,
            extra: &[],
            vibe_home: &home,
            home: Some(&home),
            key: None,
            mcp_token: None,
        })
        .unwrap();
        // Match the launcher: inherited SSH_CLIENT/SSH2_CLIENT with SHLVL=0 make Bash read .bashrc
        // instead of BASH_ENV. The app clears the environment and passes only the builder's variables.
        let out = std::process::Command::new("/bin/bash")
            .args(["-c", "printf '%s' \"${GIT_REDIRECT_STDIN-unset}\""])
            .env_clear()
            .envs(env)
            .env(vw_agent_tools::agent_env::GIT_STDIN_VAR, "NUL")
            .output()
            .unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        assert!(out.status.success(), "{case}: {out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "unset", "{case}");
    }
}
