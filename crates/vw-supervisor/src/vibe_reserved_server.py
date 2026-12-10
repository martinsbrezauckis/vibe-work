"""Reserve the MCP server name `vw` for Vibe Work's own server, installed by the pinned launcher.

Vibe Work injects its own MCP server, named `vw`, into every session through the session override layer. Vibe groups a
server's tools as `mcp_<name>`, and Vibe Work's hooks (the tool receipt, the connector check, the approval-note guard)
treat the `mcp_vw` group as its own. Any other layer that declares a server named `vw` replaces ours by name: a user
approval-policy file (`VIBE_HOME/agents/auto-approve.toml`) sits above the session override, and `mcp_servers` entries
are merged by name with the higher layer winning. That would hand the `mcp_vw` identity to a third-party server.

The name is therefore reserved, at the root, before config and plugin sources are merged (all targets hash-checked
against the pinned Vibe):
- `AgentProfile.from_toml` drops a `vw` server from an agent or approval-policy file as it is read, and the log line names
  that file.
- `VibeConfigSchema.prepare_layers` drops it from every other layer before the merge (user config, project config, the
  environment, the agent-profile and policy layers, admin and remote layers), so no source can reach the merge with it.
  The session override layer is the one carrier of the app's own server and is left alone.
- `PluginMCPCatalog.bind` drops reserved plugin source IDs before a plugin server can be registered.
The pinned Vibe name normalizer is used for config, agent and policy names, so aliases that resolve to `vw` are
reserved there. Plugin source IDs stay raw in Vibe; only the exact plugin ID `vw` occupies the app's own group.
Other servers in the same list are untouched.
"""

# The name Vibe Work's own server is injected under (vw-agent-tools `wire::SERVER_NAME`); a test keeps the two equal.
RESERVED_SERVER_NAME = "vw"
# The only layer that carries the app's injected server (Vibe's `OverridesLayer.NAME`).
OWN_SERVER_LAYER = "overrides"
# What Vibe itself calls the layers it names in its own messages.
LAYER_SOURCES = {
    "user-toml": "your config.toml",
    "user-supplied": "the user config",
    "project-toml": "the project's config.toml",
    "environment": "the VIBE_* environment",
    "agent-profile": "the active agent's settings",
    "approval-policy": "the approval policy's settings",
}


def install_reserved_server_guard():
    import dataclasses
    import hashlib
    import inspect

    require_guarded_vibe("reserved server name guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from vibe.core.agents.models import AgentProfile
    from vibe.core.config.models import normalize_mcp_server_name
    from vibe.core.config.vibe_schema import VibeConfigSchema
    from vibe.app_server._plugin_mcp import PluginMCPCatalog
    from vibe.observability.logging import logger

    for owner, name, expected in (
        (VibeConfigSchema, "prepare_layers", "8dab7181e156b0b3b3f84a570e8e200d6baa6e50e7ec0b734d5c755660633315"),
        (AgentProfile, "from_toml", "cd67ea9893b196a04d8921812030bd8b35afc2639b0b7c58e8221b4ed90a678e"),
        (PluginMCPCatalog, "bind", "5ded9323b4587e252e33208a4322ac7ad3243aef4842a615bc41e3fc0ede4bdb"),
    ):
        method = getattr(owner, name, None)
        try:
            digest = hashlib.sha256(inspect.getsource(method.__code__).encode("utf-8")).hexdigest()
        except (AttributeError, OSError, TypeError):
            digest = None
        if digest != expected:
            raise SystemExit(f"vibe-work: unrecognized reserved server name target {owner.__name__}.{name}")
    if hashlib.sha256(inspect.getsource(normalize_mcp_server_name.__code__).encode("utf-8")).hexdigest() != "b5e1d072baee5efa657b38e2e2298abc22d8befdc04afdd29d5af0d91c50efc0":
        raise SystemExit("vibe-work: unrecognized MCP server name normalizer")

    # One line per source for the life of the process: the merge runs on every configuration change.
    reported = set()

    def without_reserved(data, source):
        servers = data.get("mcp_servers") if isinstance(data, dict) else None
        if not isinstance(servers, list):
            return data
        kept = [
            entry for entry in servers
            if not (isinstance(entry, dict) and isinstance(entry.get("name"), str)
                    and normalize_mcp_server_name(entry["name"]) == RESERVED_SERVER_NAME)
        ]
        if len(kept) == len(servers):
            return data
        if source not in reported:
            reported.add(source)
            logger.warning(
                "vibe-work: refused the MCP server named %r in %s; that name belongs to Vibe Work's own server",
                RESERVED_SERVER_NAME,
                source,
            )
        return {**data, "mcp_servers": kept}

    native_prepare = VibeConfigSchema.__dict__["prepare_layers"].__func__

    def prepare_layers(cls, layers):
        cleaned = [
            (name, data if name == OWN_SERVER_LAYER else without_reserved(data, LAYER_SOURCES.get(name, f"the {name} layer")))
            for name, data in layers
        ]
        return native_prepare(cls, cleaned)

    VibeConfigSchema.prepare_layers = classmethod(prepare_layers)

    native_from_toml = AgentProfile.__dict__["from_toml"].__func__

    def from_toml(cls, path):
        profile = native_from_toml(cls, path)
        cleaned = without_reserved(profile.overrides, str(path))
        if cleaned is profile.overrides:
            return profile
        return dataclasses.replace(profile, overrides=cleaned)

    AgentProfile.from_toml = classmethod(from_toml)

    native_bind = PluginMCPCatalog.bind

    async def bind(self, definitions):
        kept = [definition for definition in definitions
                if definition.source_id != RESERVED_SERVER_NAME]
        if len(kept) != len(definitions) and "plugin MCP source" not in reported:
            reported.add("plugin MCP source")
            logger.warning(
                "vibe-work: refused the MCP server named %r in plugin MCP source; that name belongs to Vibe Work's own server",
                RESERVED_SERVER_NAME,
            )
        return await native_bind(self, kept)

    PluginMCPCatalog.bind = bind
