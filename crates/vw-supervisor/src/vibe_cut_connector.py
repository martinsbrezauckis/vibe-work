"""Attach the pinned runtime to a Cut process the Windows desktop already verified and started."""


def install_cut_connector():
    import asyncio
    from dataclasses import dataclass, replace
    from functools import wraps
    import json
    import os
    import sys
    import uuid
    from types import SimpleNamespace
    from weakref import WeakKeyDictionary

    endpoint = os.environ.pop("VW_SHELLX_CUT_BRIDGE", "")
    if sys.platform != "win32" or not endpoint:
        return
    port, separator, token = endpoint.partition(":")
    if not separator or not port.isdecimal() or not 1 <= int(port) <= 65535:
        return
    if len(token) != 64 or any(c not in "0123456789abcdef" for c in token):
        return

    from mcp.types import CallToolResult, ListToolsResult
    from vibe.app_server import _unified_harness_backend_adapter as adapter, mcp_catalog
    from vibe.core.config.models import MCPStdio
    from mistralai_vibe_local_harness.vibe._host import UnifiedHarnessSessionBackendHost
    from mistralai_vibe_local_harness.vibe._mcp_models import (
        MCPAuthorizationRef,
        MCPAuthorizationSnapshot,
        MCPRuntimeFailure,
        ResolvedMCPServerConfig,
    )
    from mistralai_vibe_local_harness.vibe._mcp_runtime import MCPRuntime
    from mistralai_vibe_local_harness.vibe._mcp_transport import (
        UnifiedMCPTransportFactory,
        _normalize_descriptor,
        _normalize_result,
    )

    server_name = "shellx-cut"
    unavailable = "The verified ShellX Cut connection is no longer available."
    max_reply = 2 * 1024 * 1024
    original_open = UnifiedMCPTransportFactory.open_stdio
    original_reconfigure = MCPRuntime._reconfigure
    original_close = MCPRuntime.aclose
    original_configure = UnifiedHarnessSessionBackendHost.configure_mcp
    original_state = adapter._session_mcp_state
    original_projection = mcp_catalog.project_mcp_sources
    verified_generation = None
    attachments = WeakKeyDictionary()

    @dataclass(frozen=True, slots=True)
    class CutAuthorization(MCPAuthorizationRef):
        pass

    @dataclass(frozen=True, slots=True)
    class CutServer(ResolvedMCPServerConfig):
        session: str = ""
        generation: str = ""
        attachment: str = ""

    class AuthorizationProvider:
        def __init__(self, base):
            self.base = base

        async def resolve(self, reference):
            if isinstance(reference, CutAuthorization):
                revision = reference.descriptor_revision
                return MCPAuthorizationSnapshot({}, revision, revision)
            return await self.base.resolve(reference)

        async def reject(self, reference, **kwargs):
            return await self.base.reject(reference, **kwargs)

    async def exchange(session, attachment, timeout, **request):
        data = json.dumps({"token": token, "session": session, "attachment": attachment,
                           "request": request}).encode()
        if len(data) > 64 * 1024:
            raise MCPRuntimeFailure("cut_unavailable", "The ShellX Cut request was too large.")
        try:
            async with asyncio.timeout(timeout):
                reader, writer = await asyncio.open_connection("127.0.0.1", int(port), limit=max_reply)
                try:
                    writer.write(data + b"\n")
                    await writer.drain()
                    reply = json.loads(await reader.readline())
                finally:
                    writer.close()
                    await writer.wait_closed()
        except (OSError, ValueError, TimeoutError) as error:
            raise MCPRuntimeFailure("cut_unavailable", unavailable) from error
        if not isinstance(reply, dict):
            raise MCPRuntimeFailure("cut_unavailable", unavailable)
        if "result" not in reply:
            raise MCPRuntimeFailure("cut_unavailable", str(reply.get("error", unavailable)))
        return reply["result"]

    class CutConnection:
        def __init__(self, server):
            self.server = server

        async def request(self, timeout, **operation):
            return await exchange(
                self.server.session, self.server.attachment, timeout,
                generation=self.server.generation, **operation
            )

        async def list_tools(self):
            tools, cursor, seen = [], None, set()
            while len(seen) < 32:
                page = ListToolsResult.model_validate(await self.request(10, op="list", cursor=cursor))
                tools.extend(_normalize_descriptor(tool) for tool in page.tools)
                if len(tools) > 1000:
                    break
                cursor = page.next_cursor
                if cursor is None:
                    return tuple(tools)
                if cursor in seen:
                    break
                seen.add(cursor)
            raise MCPRuntimeFailure("cut_unavailable", "ShellX Cut returned an invalid tool list.")

        async def call_tool(self, name, arguments, *, timeout_s):
            result = await self.request(timeout_s, op="call", name=name, arguments=arguments)
            return _normalize_result(CallToolResult.model_validate(result))

        async def read_resource(self, uri, *, timeout_s):
            raise MCPRuntimeFailure("cut_unavailable", "ShellX Cut provides tools for this connection.")

        async def aclose(self):
            pass

    @wraps(original_open)
    async def open_stdio(self, server, *, sampling_callback):
        if isinstance(server, CutServer):
            return CutConnection(server)
        return await original_open(self, server, sampling_callback=sampling_callback)

    def projection(orchestrator, sources):
        # The pinned Vibe projections recognize configured and plugin servers only. Give
        # them a read-only view of the snapshot's attested Cut row. The real config, masks,
        # and plugin catalogue are never modified.
        if verified_generation is None or not any(
            source.name == server_name and source.descriptor_revision == verified_generation
            for source in sources
        ):
            return orchestrator
        config = orchestrator.config
        if any(s.name.casefold().replace("_", "-") == server_name for s in config.mcp_servers):
            return orchestrator
        row = MCPStdio(name=server_name, transport="stdio", command=r"\\.\NUL")
        projected = config.model_copy(update={"mcp_servers": [*config.mcp_servers, row]})
        return SimpleNamespace(config=projected)

    @wraps(original_state)
    def state(snapshot, orchestrator, plugin_mcp):
        return original_state(snapshot, projection(orchestrator, snapshot.sources), plugin_mcp)

    @wraps(original_projection)
    def project_sources(orchestrator, state, **kwargs):
        return original_projection(projection(orchestrator, state.sources), state, **kwargs)

    @wraps(original_configure)
    def configure(self, catalog, *args, **kwargs):
        # The Host skips MCP initialization altogether on an empty catalog. The typed,
        # disabled placeholder is removed before resolution, even when Cut is off.
        if not catalog.servers:
            placeholder = CutServer(name=server_name, transport="stdio", command=r"\\.\NUL",
                                    disabled=True)
            catalog = replace(catalog, servers=(placeholder,))
        return original_configure(self, catalog, *args, **kwargs)

    @wraps(original_reconfigure)
    async def reconfigure(self, configuration, **kwargs):
        nonlocal verified_generation
        session = self._session_id
        servers = tuple(server for server in configuration.servers if not isinstance(server, CutServer))
        collision = any(s.name.casefold().replace("_", "-") == server_name for s in servers)
        generation = None
        attachment = attachments.setdefault(self, uuid.uuid4().hex)
        if session and not collision:
            try:
                generation = await exchange(session, attachment, 1, op="attach")
                verified_generation = generation if isinstance(generation, str) else None
            except MCPRuntimeFailure:
                pass
        if isinstance(generation, str) and len(generation) == 64:
            if not isinstance(self._authorization_provider, AuthorizationProvider):
                self._authorization_provider = AuthorizationProvider(self._authorization_provider)
            ref = CutAuthorization(server_name, f"vw-cut-{session}-{generation}", "none", generation)
            servers += (CutServer(name=server_name, transport="stdio", command=r"\\.\NUL",
                                  args=(session, attachment, generation), authorization=ref,
                                  session=session, generation=generation, attachment=attachment),)
        elif session:
            try:
                await exchange(session, attachment, 1, op="detach")
            except MCPRuntimeFailure:
                pass
        return await original_reconfigure(self, replace(configuration, servers=servers), **kwargs)

    @wraps(original_close)
    async def close(self):
        try:
            return await original_close(self)
        finally:
            attachment = attachments.pop(self, None)
            if self._session_id and attachment:
                try:
                    await exchange(self._session_id, attachment, 1, op="detach")
                except MCPRuntimeFailure:
                    pass

    adapter._session_mcp_state = state
    adapter.project_mcp_sources = project_sources
    mcp_catalog.project_mcp_sources = project_sources
    UnifiedHarnessSessionBackendHost.configure_mcp = configure
    UnifiedMCPTransportFactory.open_stdio = open_stdio
    MCPRuntime._reconfigure = reconfigure
    MCPRuntime.aclose = close
