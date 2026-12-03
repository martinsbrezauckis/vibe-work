"""Keep disabled command servers out of the pinned Vibe's forced MCP discovery.

Installed by the launcher before any runtime exists. Native disabled-source
projection and cached descriptors stay intact; no config or installed file changes.
"""


def install_mcp_refresh_guard():
    require_guarded_vibe("disabled command MCP refresh guard")  # noqa: F821 - launcher prepends version guard
    from functools import wraps
    import ntpath
    import os
    import sys
    import anyio.to_thread
    import mcp.client.stdio as stdio
    from mistralai_vibe_local_harness.vibe._mcp_models import MCPRuntimeFailure
    from mistralai_vibe_local_harness.vibe._mcp_runtime import MCPRuntime

    # The SDK otherwise re-resolves absolute Windows names, including a missing
    # saved .exe to an unconfirmed .exe.cmd. Bypass that resolver entirely for
    # absolute paths, at every connection (including reconnects).
    executable = stdio._get_executable_command
    if not getattr(executable, "_vw_literal_command", False):
        @wraps(executable)
        async def literal_command(command):
            absolute = ntpath.isabs(command) if sys.platform == "win32" else os.path.isabs(command)
            if not absolute:
                return await executable(command)
            if not await anyio.to_thread.run_sync(os.path.isfile, command, abandon_on_cancel=True):
                raise MCPRuntimeFailure(
                    "vw_command_file_unavailable",
                    "No regular file could be found at the saved command path. "
                    "Check that it exists, or remove and add the command server again.",
                )
            return command

        literal_command._vw_literal_command = True
        stdio._get_executable_command = literal_command

    original = MCPRuntime._resolve_isolated
    if getattr(original, "_vw_disabled_stdio_guard", False):
        return

    @wraps(original)
    async def resolve(self, server, semaphore, *, forced, cached_only, explicit):
        # Native forced discovery ignores disabled, then starts stdio to list tools.
        # Taking its ordinary disabled branch preserves the source without contacting it.
        if server.transport == "stdio" and server.disabled:
            forced = False
        return await original(self, server, semaphore, forced=forced,
                              cached_only=cached_only, explicit=explicit)

    resolve._vw_disabled_stdio_guard = True
    MCPRuntime._resolve_isolated = resolve
