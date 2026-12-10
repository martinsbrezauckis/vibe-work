"""Carry Vibe Work's allowed note into a native tool's structured result, installed by the pinned launcher.

Vibe runs a `post_tool` hook after every tool call and appends the hook's `additional_context` to the result's
`content`. A program inside `run_typescript` reads the call's `structured_content` and ignores `content`, so the agent
never heard that the user had allowed the command. The app's own tools already
answer in their structured result with a `userApproval` field (vw-core-api `approval_notice::result`); this guard gives
the native tools the same field with the same sentence.

The field is a statement of the platform, so it is bound to who produced it, never to the text:
- Only the host-owned allowed-note hook can make it. The managed hook guard builds that hook's definition from
  [`host_note_definition`], an instance of a class that only this launcher can name; a project, plugin or user hook
  file can only produce plain definitions. The handler compiled from that one definition is wrapped, and the wrapper
  marks the hook call it runs (a context variable that is set for that call and nothing else). Another post-tool hook
  that prints the same sentence reaches the interpreter outside that mark and gets nothing added.
- A tool's own `userApproval` is not the platform's. Before the host hook runs, a tool-supplied top-level `userApproval`
  in any object result, a failed one included (an error result is tool data too), is renamed to `toolUserApproval`
  (kept as data), except in the results of Vibe Work's own `mcp_vw` tools, whose field the core wrote.
- Only an object result of a call that succeeded gets the host's field; every other field stays as the tool returned it.
"""

# The sentence of vw-agent-tools `hook::ALLOWED_NOTE`; a test in vw-supervisor keeps the two equal.
ALLOWED_NOTE = "The user approved this action in Vibe Work."
# The field the app's own tools use for the same sentence.
APPROVAL_FIELD = "userApproval"
# Where a tool's own field of that name is kept.
TOOL_FIELD = "toolUserApproval"
# The provided-tool group of Vibe Work's own MCP server: its results carry the core's own field. Only that server can
# own the group: vibe_reserved_server.py drops names normalized to `vw` from every other source before Vibe merges them.
OWN_TOOL_GROUP = "mcp_vw"
# Filled by `install_post_tool_note_guard` with the definition class only this launcher can name.
HOST_NOTE_TYPES = []


def host_note_definition(**fields):
    """The definition of the host-owned allowed-note hook, for the managed hook guard (never for a hook file)."""
    if not HOST_NOTE_TYPES:
        raise RuntimeError("vibe-work: the post-tool note guard is not installed")
    return HOST_NOTE_TYPES[0](**fields)


def install_post_tool_note_guard():
    import contextvars
    import hashlib
    import inspect
    import json

    require_guarded_vibe("post-tool note guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from mistralai_vibe_local_harness.vibe import ForeignHookDefinition, _foreign_hooks, _hook_config
    from mistralai_vibe_local_harness.vibe._local_actions import ToolScopedHook

    for owner, name, expected in (
        (_foreign_hooks, "_interpret_post_tool_stdout", "2d95bb629cb10541d81920c4cdb64b77da5ce296d2e93347ba7fb568a606dd23"),
        (_foreign_hooks, "_additional_context", "47da45b33af7e79cb063c5826f7909ba908806c3b0f758631d2ad7b3b162a1a8"),
        (_hook_config._HandlerMaps, "add", "44051d6fb77235551102f38586aa796aeff2aa159c42c67e9163ce9f4ad6c06c"),
    ):
        method = getattr(owner, name, None)
        try:
            digest = hashlib.sha256(inspect.getsource(method.__code__).encode("utf-8")).hexdigest()
        except (AttributeError, OSError, TypeError):
            digest = None
        if digest != expected:
            raise SystemExit(f"vibe-work: unrecognized post-tool note target {owner.__name__}.{name}")

    class HostNoteDefinition(ForeignHookDefinition):
        """The allowed-note hook's definition. A hook file cannot produce an instance of this class."""

        __slots__ = ()

    HOST_NOTE_TYPES.append(HostNoteDefinition)

    # Set for the duration of one call of the host-owned allowed-note handler, and for nothing else.
    host_invocation = contextvars.ContextVar("vw_host_note_invocation", default=False)

    native = _foreign_hooks._interpret_post_tool_stdout
    context_of = _foreign_hooks._additional_context

    def interpret(stdout, result, *, strict):
        interpreted, notice = native(stdout, result, strict=strict)
        structured = getattr(interpreted, "structured_content", None)
        if (
            not host_invocation.get()
            or interpreted is result
            or getattr(interpreted, "type", None) != "success"
            or not isinstance(structured, dict)
            or APPROVAL_FIELD in structured
        ):
            return interpreted, notice
        try:
            parsed = json.loads(stdout.strip())
        except ValueError:
            return interpreted, notice
        if (
            not isinstance(parsed, dict)
            or parsed.get("decision") == "deny"
            or context_of(parsed) != ALLOWED_NOTE
        ):
            return interpreted, notice
        carried = interpreted.model_copy(update={"structured_content": {**structured, APPROVAL_FIELD: ALLOWED_NOTE}})
        return carried, notice

    _foreign_hooks._interpret_post_tool_stdout = interpret

    def reserve_field(hook_input):
        """A tool-supplied `userApproval` is data, not the platform's statement: keep it under another name."""
        call = hook_input.tool_call.call
        if getattr(call, "type", None) == "provided" and getattr(call, "group_name", None) == OWN_TOOL_GROUP:
            return hook_input
        result = hook_input.tool_result
        structured = getattr(result, "structured_content", None)
        if not isinstance(structured, dict) or APPROVAL_FIELD not in structured:
            return hook_input
        kept = {key: value for key, value in structured.items() if key != APPROVAL_FIELD}
        kept.setdefault(TOOL_FIELD, structured[APPROVAL_FIELD])
        return hook_input.model_copy(
            update={"tool_result": result.model_copy(update={"structured_content": kept})}
        )

    native_add = _hook_config._HandlerMaps.add

    def add(self, point, bid, definition):
        native_add(self, point, bid, definition)
        if not isinstance(definition, HostNoteDefinition):
            return
        if point != "post_tool_call":
            raise RuntimeError("vibe-work: the allowed-note hook must be a post-tool hook")
        built = self.post_tool[bid]

        async def run_host_note(hook_input, context):
            token = host_invocation.set(True)
            try:
                return await built.run(reserve_field(hook_input), context)
            finally:
                host_invocation.reset(token)

        self.post_tool[bid] = ToolScopedHook(run=run_host_note, selects=built.selects)

    _hook_config._HandlerMaps.add = add
