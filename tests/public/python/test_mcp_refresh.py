"""Real pinned MCP transports: forced refresh must never start disabled stdio.

Run with Vibe's Python; the supervisor crate invokes this regression as well.
Two runtimes use a PID-writing stdio server so a short-lived start is observable.
"""
import asyncio
from dataclasses import replace
import os
from pathlib import Path
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

import mcp.client.stdio as sdk_stdio
from mistralai_vibe_local_harness.vibe._mcp_models import MCPRuntimeFailure

from mistralai_vibe_local_harness.vibe._mcp_models import (
    MCPAuthorizationRef, MCPAuthorizationSnapshot, MCPDescriptorCachePolicy,
    ResolvedMCPCatalog, ResolvedMCPServerConfig,
)
from mistralai_vibe_local_harness.vibe._mcp_runtime import MCPRuntime

REPO = Path(__file__).resolve().parents[3]
SOURCE = REPO / "crates/vw-supervisor/src"
# On the old source the test exercises native forced discovery and fails on its PID marker.
guard = SOURCE / "vibe_mcp_refresh.py"
if guard.exists():
    namespace = {}
    exec((SOURCE / "vibe_guard_versions.py").read_text(), namespace)
    exec(guard.read_text(), namespace)
    namespace["install_mcp_refresh_guard"]()

FIXTURE = '''import json, os, sys
with open(sys.argv[1], "a") as marker:
    marker.write(str(os.getpid()) + "\\n")
for raw in sys.stdin:
    message = json.loads(raw)
    if "id" not in message:
        continue
    if message.get("method") == "initialize":
        result = {"protocolVersion": message["params"]["protocolVersion"],
                  "capabilities": {"tools": {}}, "serverInfo": {"name": "fixture", "version": "1"}}
    elif message.get("method") == "tools/list":
        with open(sys.argv[2]) as tool_name:
            name = tool_name.read().strip()
        result = {"tools": [{"name": name, "inputSchema": {"type": "object"}}]}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
'''


class NoCredentials:
    async def resolve(self, reference):
        return MCPAuthorizationSnapshot({}, "local", reference.descriptor_revision)


class Refresh(unittest.IsolatedAsyncioTestCase):
    async def test_slow_file_probe_does_not_block_other_tasks_and_can_be_cancelled(self):
        # A drive-less slash path is not absolute on Windows and bypasses the file probe.
        command = os.path.abspath("vw-test-slow-command")
        self.assertTrue(os.path.isabs(command))
        started = threading.Event()
        release = threading.Event()
        finished = threading.Event()
        real_isfile = os.path.isfile

        def slow_isfile(path):
            if path != command:
                return real_isfile(path)
            started.set()
            release.wait()
            finished.set()
            return True

        # A watchdog releases the synchronous old implementation so a red test cannot hang the loop.
        watchdog = threading.Timer(8, release.set)
        watchdog.daemon = True
        watchdog.start()
        task = None
        try:
            with patch("os.path.isfile", side_effect=slow_isfile):
                task = asyncio.create_task(sdk_stdio._get_executable_command(command))

                async def other_task():
                    while not started.is_set():
                        await asyncio.sleep(0.005)
                    return not finished.is_set() and not release.is_set()

                self.assertTrue(await asyncio.wait_for(other_task(), 12),
                                "another task could not progress while the file probe was blocked")
                task.cancel()
                with self.assertRaises(asyncio.CancelledError):
                    await asyncio.wait_for(task, 3)
                self.assertFalse(finished.is_set(), "cancellation waited for the file probe")
                self.assertFalse(release.is_set(), "probe was released before cancellation")
        finally:
            release.set()
            watchdog.cancel()
            if task is not None and not task.done():
                task.cancel()
                await asyncio.gather(task, return_exceptions=True)
            if started.is_set():
                await asyncio.to_thread(finished.wait, 2)

    async def test_saved_windows_absolute_exe_never_resolves_to_sibling(self):
        command = r"C:\Users\Ana\AppData\Local\ShellX Cut\cutd.exe"
        sibling = command + ".cmd"
        # Model the pinned Windows SDK resolver on Linux: it would select the sibling.
        with patch.object(sys, "platform", "win32"), \
             patch.object(sdk_stdio, "get_windows_executable_command", return_value=sibling) as resolve, \
             patch("os.path.isfile", return_value=False):
            with self.assertRaises(MCPRuntimeFailure) as failure:
                await sdk_stdio._get_executable_command(command)
            self.assertIn("file", str(failure.exception).lower())
            resolve.assert_not_called()
        with patch.object(sys, "platform", "win32"), \
             patch.object(sdk_stdio, "get_windows_executable_command", return_value=sibling) as resolve, \
             patch("os.path.isfile", return_value=True):
            self.assertEqual(await sdk_stdio._get_executable_command(command), command)
            resolve.assert_not_called()
        with patch.object(sys, "platform", "win32"), \
             patch.object(sdk_stdio, "get_windows_executable_command", return_value="resolved.cmd") as resolve:
            self.assertEqual(await sdk_stdio._get_executable_command("tool"), "resolved.cmd")
            resolve.assert_called_once_with("tool")

    async def test_missing_saved_file_reports_reason_in_runtime_source(self):
        with tempfile.TemporaryDirectory(prefix="vw-mcp-missing-") as folder:
            root = Path(folder)
            server = ResolvedMCPServerConfig(
                name="missing", transport="stdio", command=str(root / "missing"),
                authorization=MCPAuthorizationRef("missing", "missing", "none", "local"),
            )
            runtime = MCPRuntime(cache_root=root / "cache", cache_policy=MCPDescriptorCachePolicy(),
                                 authorization_provider=NoCredentials())
            try:
                snapshot = await runtime.reconfigure(ResolvedMCPCatalog("test", (server,)),
                                                     force_remote_discovery=True)
                self.assertEqual(snapshot.sources[0].error, "vw_command_file_unavailable")
            finally:
                await runtime.aclose()

    async def test_two_chats_refresh_disabled_and_enabled_stdio(self):
        with tempfile.TemporaryDirectory(prefix="vw-mcp-refresh-") as folder:
            root = Path(folder)
            fixture = root / "server.py"
            fixture.write_text(FIXTURE)
            paused_marker = root / "paused-pids"
            active_marker = root / "active-pids"
            tool_name = root / "tool-name"
            tool_name.write_text("ping")
            paused = ResolvedMCPServerConfig(
                name="paused", transport="stdio", command=sys.executable,
                args=(str(fixture), str(paused_marker), str(tool_name)), disabled=True,
                authorization=MCPAuthorizationRef("paused", "paused", "none", "local"),
            )
            active = replace(paused, name="active", disabled=False,
                             args=(str(fixture), str(active_marker), str(tool_name)),
                             authorization=MCPAuthorizationRef("active", "active", "none", "local"))
            catalog = ResolvedMCPCatalog("test", (paused, active))
            runtimes = [MCPRuntime(cache_root=root / str(i),
                                   cache_policy=MCPDescriptorCachePolicy(),
                                   authorization_provider=NoCredentials()) for i in range(2)]
            try:
                for name in ["ping", "ping_updated"]:
                    tool_name.write_text(name)
                    snapshots = await asyncio.gather(*(runtime.reconfigure(
                        catalog, force_remote_discovery=True) for runtime in runtimes))
                    self.assertFalse(paused_marker.exists(),
                                     "forced refresh started the disabled stdio process")
                    self.assertTrue(active_marker.exists(), "enabled stdio was not discovered")
                    for snapshot in snapshots:
                        self.assertEqual({s.name: s.status for s in snapshot.sources},
                                         {"paused": "disabled", "active": "enabled"})
                        self.assertTrue(any(route.descriptor.server_name == "active"
                                            for route in snapshot.routes.values()))
                        self.assertEqual({route.descriptor.remote_name
                                          for route in snapshot.routes.values()}, {name})
                        self.assertFalse(any(route.descriptor.server_name == "paused"
                                             for route in snapshot.routes.values()))
                self.assertTrue(paused.disabled)
                print("MCP_REFRESH chats=2 repeated_refresh=ok paused_starts=0 enabled_tools=updated")
            finally:
                await asyncio.gather(*(runtime.aclose() for runtime in runtimes))

    async def test_cached_then_disabled_source_stays_visible_without_restart(self):
        with tempfile.TemporaryDirectory(prefix="vw-mcp-cached-") as folder:
            root = Path(folder)
            fixture = root / "server.py"
            fixture.write_text(FIXTURE)
            marker = root / "pids"
            tool_name = root / "tool-name"
            tool_name.write_text("ping")
            server = ResolvedMCPServerConfig(
                name="cached", transport="stdio", command=sys.executable,
                args=(str(fixture), str(marker), str(tool_name)),
                authorization=MCPAuthorizationRef("cached", "cached", "none", "local"),
            )
            runtime = MCPRuntime(cache_root=root / "cache", cache_policy=MCPDescriptorCachePolicy(),
                                 authorization_provider=NoCredentials())
            try:
                await runtime.reconfigure(ResolvedMCPCatalog("on", (server,)),
                                          force_remote_discovery=True)
                starts = marker.read_text()
                disabled = ResolvedMCPCatalog("off", (replace(server, disabled=True),))
                await runtime.reconfigure(disabled, force_remote_discovery=False)
                snapshot = await runtime.reconfigure(disabled, force_remote_discovery=True)
                self.assertEqual(marker.read_text(), starts, "disabled cached server restarted")
                self.assertEqual(snapshot.sources[0].status, "disabled")
                self.assertEqual(snapshot.sources[0].descriptors[0].remote_name, "ping")
                self.assertFalse(snapshot.routes)
                snapshot = await runtime.reconfigure(ResolvedMCPCatalog("empty", ()),
                                                     force_remote_discovery=True)
                self.assertFalse(snapshot.sources)
                self.assertEqual(marker.read_text(), starts)
                print("MCP_REFRESH cached_disabled=visible paused_restarts=0 empty_catalog=ok")
            finally:
                await runtime.aclose()


if __name__ == "__main__":
    unittest.main()
