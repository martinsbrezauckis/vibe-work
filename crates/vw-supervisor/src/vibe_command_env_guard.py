"""Keep Vibe Work's service tokens out of every command an agent starts.

Installed by the app launcher only: a Vibe CLI the user starts is not launched by it and keeps its own key.

The server holds the proxy token as MISTRAL_API_KEY and the MCP forwarder token as VW_MCP_TOKEN (vw-supervisor
`env.rs`), and Vibe starts each agent command with a copy of its whole environment. Removing them in the shell start-up
file (`shell_env.rs`) reaches only a bash that reads BASH_ENV: on macOS Vibe picks zsh, and the user can configure
any other shell. So they are removed from the environment at the points where Vibe starts an agent command, whichever
shell it picked:
- `_sandbox_helper.spawn_shell`, the one place the bash tool starts a command (the shell ownership guard wraps the
  same function, passes the environment it gets to the process it starts and removes them there as well, so the
  order of the two does not matter);
- `_sandbox_helper.login_shell`, which runs the shell's login profile once per session with the environment the
  command is about to get, so that profile and the environment it dumps never hold them;
- the terminal backends' `start_terminal` (POSIX and Windows), which starts the background processes the agent asks
  for; on Windows the same two routes start Git Bash, PowerShell and a shell the user configured, whatever the
  Rust wrapper (`vw-agent-tools` `git_bash.rs`) did or could not do;
- the legacy `vibe.core.utils.shell._shell_environment`, the older spawn route inside the same pinned Vibe.

The names are the same list as `vw_agent_tools::agent_env::SERVICE_TOKEN_VARS` (a Rust test keeps them equal). A
command that reads the server's own memory or `/proc/<pid>/environ` as the same user is outside what this can prevent.
Installed by the launcher; a Vibe outside the guarded list stops the start (vibe_guard_versions.py).
"""

SERVICE_TOKEN_NAMES = ("MISTRAL_API_KEY", "VW_MCP_TOKEN")


def without_service_tokens(env):
    """A copy of the command environment `env` without the service tokens. Also used by the shell ownership guard.

    Windows environment names are case-insensitive, so there any spelling of a token name is the token.
    """
    import sys

    if sys.platform == "win32":
        names = frozenset(name.upper() for name in SERVICE_TOKEN_NAMES)
        return {name: value for name, value in env.items() if name.upper() not in names}
    names = frozenset(SERVICE_TOKEN_NAMES)
    return {name: value for name, value in env.items() if name not in names}


def install_command_env_guard():
    import sys
    from functools import wraps

    require_guarded_vibe("agent command environment")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from mistralai_vibe_local_harness.vibe import _sandbox_helper
    from vibe.core.utils import shell as legacy_shell

    clean = without_service_tokens

    spawn_shell = _sandbox_helper.spawn_shell

    @wraps(spawn_shell)
    async def spawn(argv, *, cwd, env):
        return await spawn_shell(argv, cwd=cwd, env=clean(env))

    _sandbox_helper.spawn_shell = spawn

    login_shell = _sandbox_helper.login_shell

    @wraps(login_shell)
    def login(shell, env, *args, **kwargs):
        return login_shell(shell, clean(env), *args, **kwargs)

    _sandbox_helper.login_shell = login

    def guard_terminals(backend):
        start_terminal = backend.start_terminal

        @wraps(start_terminal)
        def start(self, *, shell, command, cwd, env):
            return start_terminal(self, shell=shell, command=command, cwd=cwd, env=clean(env))

        backend.start_terminal = start

    if sys.platform != "win32":
        from mistralai_vibe_local_harness.vibe._processes import _posix

        # _posix imported the function by name: its own reference is the one the backend calls.
        _posix.login_shell = login
        guard_terminals(_posix.PosixTerminalBackend)
    else:
        from mistralai_vibe_local_harness.vibe._processes import _windows

        # Git Bash, PowerShell and the shell the person configured are all started by these two routes.
        guard_terminals(_windows.WindowsTerminalBackend)

    shell_environment = legacy_shell._shell_environment

    @wraps(shell_environment)
    def environment():
        return clean(shell_environment())

    legacy_shell._shell_environment = environment
