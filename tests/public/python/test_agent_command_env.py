"""Real pinned Vibe: an agent command never gets Vibe Work's service tokens, whichever shell Vibe picks.

Run with Vibe's Python; the supervisor crate invokes this regression as well (`adapter_file_tests.rs`).
The server's environment holds the proxy token as MISTRAL_API_KEY and the MCP forwarder token as VW_MCP_TOKEN. Vibe
starts each agent command with a copy of it and picks the shell itself: zsh when there is one (macOS), else bash,
else sh, or the shell the person configured. A bash start-up file cannot reach those, so the guard removes the names
where Vibe starts the command. Synthetic tokens only; the child's environment is read back through `env`.
On the old source (no guard file) the test runs Vibe's own route and fails on the tokens it finds.
"""
import asyncio
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

REPO = Path(__file__).resolve().parents[3]
SOURCE = REPO / "crates/vw-supervisor/src"
TOKENS = {
    "MISTRAL_API_KEY": "vw-test-proxy-token-0123456789abcdef",
    "VW_MCP_TOKEN": "vw-test-mcp-token-fedcba9876543210",
}

namespace = {}
exec((SOURCE / "vibe_guard_versions.py").read_text(), namespace)
guard = SOURCE / "vibe_command_env_guard.py"
if guard.exists():
    exec(guard.read_text(), namespace)
    namespace["install_command_env_guard"]()

from mistralai_vibe_local_harness.vibe import _sandbox_helper, _shell_tools  # noqa: E402
from mistralai_vibe_local_harness.vibe._runtime_config import LocalRuntimeAdapterConfig  # noqa: E402


def fake_shell(folder, name):
    """A shell named `name` that runs `sh`: Vibe picks it by name on PATH, and the commands below stay portable."""
    path = Path(folder) / name
    path.write_text('#!/bin/sh\nexec /bin/sh "$@"\n')
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


async def environment_of(config):
    """The names and values `env` printed for a command started through Vibe's own bash route."""
    spawned = await _shell_tools._spawn_bash_command("env", config)
    out = await spawned.process.stdout.read()
    await spawned.process.wait()
    return dict(line.split("=", 1) for line in out.decode().splitlines() if "=" in line)


@unittest.skipIf(sys.platform == "win32", "POSIX shells")
class PosixCommandEnvironment(unittest.TestCase):
    def run_command(self, shell_name, configured=None):
        with tempfile.TemporaryDirectory() as folder:
            fake_shell(folder, shell_name)
            if configured is not None:
                fake_shell(folder, configured)
            config = LocalRuntimeAdapterConfig(shell=configured)
            path = f"{folder}:{os.environ['PATH']}"
            with patch.dict(os.environ, {**TOKENS, "PATH": path}):
                return asyncio.run(environment_of(config))

    def check_clean(self, seen):
        for name, value in TOKENS.items():
            self.assertFalse(name in seen, f"{name} reached the command")
            self.assertFalse(value in seen.values(), f"the value of {name} reached the command")
        self.assertTrue("PATH" in seen, "the command still has its ordinary environment")

    def test_zsh_which_ignores_bash_env_gets_no_service_token(self):
        self.check_clean(self.run_command("zsh"))

    def test_a_configured_shell_gets_no_service_token(self):
        self.check_clean(self.run_command("zsh", configured="fish"))

    def test_bash_gets_no_service_token(self):
        self.check_clean(self.run_command("bash"))

    @unittest.skipIf(shutil.which("zsh") is None, "needs a real zsh (macOS has one)")
    def test_a_real_zsh_gets_no_service_token(self):
        # The macOS case: a real zsh, which ignores BASH_ENV.
        from mistralai_vibe_local_harness.vibe._processes._posix import PosixTerminalBackend

        with patch.dict(os.environ, {**TOKENS, "SHELL": "/bin/bash"}):
            chosen = PosixTerminalBackend().resolve_shell(None, dict(os.environ))
            self.assertEqual(Path(chosen).name, "zsh", "Vibe picked another shell than zsh")
            self.check_clean(asyncio.run(environment_of(LocalRuntimeAdapterConfig())))

    def test_a_background_process_gets_no_service_token(self):
        from mistralai_vibe_local_harness.vibe._processes._posix import PosixTerminalBackend

        with tempfile.TemporaryDirectory() as folder:
            shell = fake_shell(folder, "zsh")
            env = {**os.environ, **TOKENS, "PATH": f"{folder}:{os.environ['PATH']}"}
            terminal = PosixTerminalBackend().start_terminal(
                shell=str(shell), command="env", cwd=Path(folder), env=env
            )
            out = b""
            try:
                while terminal.wait_readable(5.0):
                    try:
                        chunk = terminal.read(65536)
                    except OSError:
                        break
                    if not chunk:
                        break
                    out += chunk
            finally:
                try:
                    terminal.wait(5.0)
                finally:
                    terminal.close()
        text = out.decode(errors="replace")
        self.assertTrue("PATH=" in text, "the process ran")
        for name, value in TOKENS.items():
            self.assertFalse(name + "=" in text, f"{name} reached the process")
            self.assertFalse(value in text, f"the value of {name} reached the process")

    def test_the_legacy_shell_route_starts_no_command_with_a_service_token(self):
        from vibe.core.utils.shell import spawn_shell_command

        async def run():
            process = await spawn_shell_command("env", cwd=Path(tempfile.gettempdir()))
            out = await process.stdout.read()
            await process.wait()
            return out.decode()

        with patch.dict(os.environ, TOKENS):
            text = asyncio.run(run())
        self.assertTrue("PATH=" in text, "the command ran")
        for name, value in TOKENS.items():
            self.assertFalse(name + "=" in text, f"{name} reached the legacy command")
            self.assertFalse(value in text, f"the value of {name} reached the legacy command")

    def test_the_ownership_guard_alone_also_strips_the_tokens(self):
        # The shell ownership guard hands the environment it receives to the process it starts, so it strips the
        # tokens itself. A fresh interpreter: only that guard is installed there.
        files = [SOURCE / "vibe_guard_versions.py"]
        if guard.exists():
            files.append(guard)
        files.append(SOURCE / "vibe_shell_ownership.py")
        script = (
            "import asyncio, os, sys\n"
            "ns = {}\n"
            "for name in sys.argv[1:]:\n"
            "    exec(open(name).read(), ns)\n"
            "import vibe.app_server._unified_harness_backend_adapter as adapter\n"
            "ns['install_shell_ownership_guard'](adapter)\n"
            "from mistralai_vibe_local_harness.vibe import _sandbox_helper\n"
            "async def run():\n"
            "    p = await _sandbox_helper.spawn_shell(['/usr/bin/env'], cwd='/', env=dict(os.environ))\n"
            "    out = await p.stdout.read()\n"
            "    await p.wait()\n"
            "    return out.decode()\n"
            "print(asyncio.run(run()))\n"
        )
        done = subprocess.run(
            [sys.executable, "-I", "-c", script, *map(str, files)],
            env={**os.environ, **TOKENS},
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertTrue("PATH=" in done.stdout, "the command ran")
        for name, value in TOKENS.items():
            self.assertFalse(name + "=" in done.stdout, f"{name} reached the command")
            self.assertFalse(value in done.stdout, f"the value of {name} reached the command")


class EnvironmentNames(unittest.TestCase):
    def test_the_legacy_shell_route_gets_no_service_token(self):
        # Vibe's older route inside the same pinned release builds the command environment from this process's.
        from vibe.core.utils import shell as legacy

        with patch.dict(os.environ, TOKENS):
            seen = legacy._shell_environment()
        for name, value in TOKENS.items():
            self.assertFalse(name in seen, f"{name} reached the legacy command")
            self.assertFalse(value in seen.values(), f"the value of {name} reached the legacy command")

    def test_windows_matches_the_names_in_any_case(self):
        # Windows environment names are case-insensitive: a spelling of a token name is the token.
        with patch.object(sys, "platform", "win32"):
            kept = namespace["without_service_tokens"](
                {"Mistral_Api_Key": "a", "vw_mcp_token": "b", "PATH": "c", "MISTRAL_API_KEY_SUFFIX": "d"}
            )
        self.assertEqual(kept, {"PATH": "c", "MISTRAL_API_KEY_SUFFIX": "d"})

    def test_posix_matches_the_names_exactly(self):
        with patch.object(sys, "platform", "linux"):
            kept = namespace["without_service_tokens"]({"Mistral_Api_Key": "a", "MISTRAL_API_KEY": "b"})
        self.assertEqual(kept, {"Mistral_Api_Key": "a"})


@unittest.skipUnless(sys.platform == "win32", "Windows shells")
class WindowsCommandEnvironment(unittest.TestCase):
    """The same checks on a real Windows host: Git Bash, PowerShell and a background process, with a name spelled in
    mixed case as well."""

    TOKENS = {**TOKENS, "Mistral_Api_Key": "vw-test-mixed-case-token-0123456789"}

    def run_command(self, environment):
        config = LocalRuntimeAdapterConfig(command_environment=environment)
        if environment == "git_bash":
            command = "env"
        else:
            command = "Get-ChildItem Env: | ForEach-Object { $_.Name + '=' + $_.Value }"

        async def run():
            with patch.dict(os.environ, TOKENS):
                spawned = await _shell_tools._spawn_bash_command(command, config)
            out = await spawned.process.stdout.read()
            await spawned.process.wait()
            return out.decode(errors="replace")

        return asyncio.run(run())

    def check_clean(self, text):
        self.assertTrue("PATH=" in text.upper(), "the command ran")
        for name, value in TOKENS.items():
            self.assertFalse(value in text, f"the value of {name} reached the command")
            self.assertFalse(name.upper() + "=" in text.upper(), f"{name} reached the command")

    def test_powershell_gets_no_service_token(self):
        self.check_clean(self.run_command("powershell"))

    def test_git_bash_gets_no_service_token(self):
        self.check_clean(self.run_command("git_bash"))

    def test_a_mixed_case_spelling_gets_no_service_token_through_the_spawn(self):
        async def run():
            env = {**os.environ, "Mistral_Api_Key": self.TOKENS["Mistral_Api_Key"]}
            process = await _sandbox_helper.spawn_shell(
                ["cmd.exe", "/d", "/c", "set"], cwd=os.getcwd(), env=env
            )
            out = await process.stdout.read()
            await process.wait()
            return out.decode(errors="replace")

        text = asyncio.run(run())
        self.assertTrue("PATH=" in text.upper(), "the command ran")
        self.assertFalse(self.TOKENS["Mistral_Api_Key"] in text, "a mixed-case token reached cmd.exe")

    def test_a_background_process_gets_no_service_token(self):
        from mistralai_vibe_local_harness.vibe._processes._windows import WindowsTerminalBackend

        backend = WindowsTerminalBackend("powershell")
        shell = backend.resolve_shell(None, dict(os.environ))
        env = {**os.environ, **self.TOKENS}
        terminal = backend.start_terminal(
            shell=shell,
            command="Get-ChildItem Env: | ForEach-Object { $_.Name + '=' + $_.Value }; exit 0",
            cwd=Path(os.getcwd()),
            env=env,
        )
        out = b""
        try:
            for _ in range(60):
                if terminal.poll() is not None and not terminal.wait_readable(0.5):
                    break
                if terminal.wait_readable(1.0):
                    chunk = terminal.read(65536)
                    if not chunk:
                        break
                    out += chunk
        finally:
            try:
                terminal.wait(5.0)
            finally:
                terminal.close()
        text = out.decode(errors="replace")
        self.assertTrue("PATH=" in text.upper(), "the process ran")
        for name, value in self.TOKENS.items():
            self.assertFalse(value in text, f"the value of {name} reached the process")


class InstallOrder(unittest.TestCase):
    def test_the_env_guard_is_installed_after_the_ownership_guard(self):
        source = (SOURCE / "vibe_child_stop.py").read_text()
        if not guard.exists():
            self.fail("vibe_command_env_guard.py is not in the launcher yet")
        self.assertLess(
            source.index("install_shell_ownership_guard(adapter)"),
            source.index("install_command_env_guard()"),
        )


if __name__ == "__main__":
    unittest.main()
