"""Bind host-generated hooks before workspace configuration and check final tool inputs."""


def install_managed_hook_guard():
    from contextvars import ContextVar
    from dataclasses import replace
    import hashlib
    import inspect
    import os
    import tomllib

    from pydantic import ValidationError

    require_guarded_vibe("managed hook guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from mistralai_vibe_local_harness.vibe import ForeignHookDefinition, _foreign_hooks, _local_actions
    from mistralai_vibe_local_harness.vibe._hook_matcher import binding_id
    from vibe.app_server import _runtime
    from vibe.core.hooks import config
    from vibe.core.hooks.models import HookConfigIssue, HookConfigResult

    for owner, name, expected in (
        (config, "load_hooks_from_fs", "5370fa761f96871d18ebbf4bffa3258c0015e87aa9a596bc1649119e848e9474"),
        (_runtime, "_foreign_hook_definitions", "3adbb3822592b02dc58a89f0a276d99427c168c299e98150d6bfa81b7c76baf6"),
        (_local_actions, "run_pre_tool_call_hooks", "cb11aaa518d1a043f0e84f7e66cb59e3d43ec1bd0d338390f5646a96c94ca62a"),
        (_foreign_hooks, "_stdin_payload", "b1d5ad74a721eae9f65ae3c7c67d73989cc24325945897c8d82ec3f3ba7ef97d"),
    ):
        method = getattr(owner, name, None)
        try:
            digest = hashlib.sha256(inspect.getsource(method.__code__).encode("utf-8")).hexdigest()
        except (AttributeError, OSError, TypeError):
            digest = None
        if digest != expected:
            raise SystemExit(f"vibe-work: unrecognized managed hook guard target {owner.__name__}.{name}")

    host_config = os.environ.pop("VW_MANAGED_HOOKS", None)
    if host_config is None:
        return
    pre_name = "vibe-work safety reminder"
    post_name = "vibe-work allowed note"
    try:
        root = config._StrictHooksTomlRoot.model_validate(tomllib.loads(host_config))
        managed = [config.StrictHookConfig.model_validate(hook) for hook in root.hooks]
    except (ValidationError, tomllib.TOMLDecodeError):
        raise SystemExit("vibe-work: invalid host-managed hook configuration") from None
    shapes = [(hook.name, hook.type.value, hook.strict) for hook in managed]
    if shapes not in ([(pre_name, "pre_tool", True)], [(pre_name, "pre_tool", True), (post_name, "post_tool", False)]):
        raise SystemExit("vibe-work: invalid host-managed hook registrations")
    pre = managed[0]
    if pre.match != "*":
        raise SystemExit("vibe-work: the host-managed pre-tool check must match all calls")
    reserved = {hook.name: hook for hook in managed}

    native_definitions = _runtime._foreign_hook_definitions
    native_chain = _local_actions.run_pre_tool_call_hooks
    managed_binding = binding_id("user", pre_name)
    managed_check = _foreign_hooks.build_pre_tool_call_handler(
        name=pre.name, command=pre.command, match=pre.match, timeout_s=pre.timeout, strict=pre.strict,
    )

    managed_invocation = ContextVar("vw_managed_pre_tool_invocation", default=None)
    native_payload = _foreign_hooks._stdin_payload
    producer_pid = os.getpid()
    try:
        producer_start = native_process_start_token(producer_pid)  # noqa: F821 - the launcher supplies this
    except OSError:
        producer_start = None

    def payload_with_managed_turn(hook_input, context):
        payload = native_payload(hook_input, context)
        selected = managed_invocation.get()
        turn_id = context.turn_id
        if (selected is not None and selected[0] is hook_input and selected[1] is context
                and isinstance(turn_id, str) and 0 < len(turn_id) <= 256
                and producer_start is not None):
            payload["vw_hook_turn"] = {
                "turnId": turn_id,
                "pid": producer_pid,
                "startToken": producer_start,
            }
        return payload

    def load_with_managed_hooks(*, harness_files=None):
        manager = harness_files or config.get_harness_files_manager()
        seen = set()
        mirrored = set()
        selected = list(managed)
        issues = []
        for path in manager.hook_files:
            result = config.load_hooks_file(path)
            issues.extend(result.issues)
            for hook in result.hooks:
                own = reserved.get(hook.name)
                if own is not None:
                    # The host still writes a copy for old readers. It plays no role in binding.
                    if (path == manager.user_hook_file and hook.name not in mirrored
                            and hook.model_dump() == own.model_dump()):
                        mirrored.add(hook.name)
                        continue
                    issues.append(HookConfigIssue(file=path, message=f"Hook name {hook.name!r} is reserved by Vibe Work"))
                elif hook.name in seen:
                    issues.append(HookConfigIssue(file=path, message=f"Duplicate hook name: {hook.name!r}"))
                else:
                    seen.add(hook.name)
                    selected.append(hook)
        return HookConfigResult(hooks=selected, issues=issues)

    def bind_with_managed_hooks(result, *, harness_files, cwd, plugin_hooks=(), session_plugins=None):
        # The native binder derives origins by rereading hook names. Bind the host-owned
        # records explicitly so a project cannot change their stored source identity.
        ordinary = result.model_copy(update={"hooks": [hook for hook in result.hooks if hook.name not in reserved]})
        definitions = native_definitions(
            ordinary, harness_files=harness_files, cwd=cwd,
            plugin_hooks=plugin_hooks, session_plugins=session_plugins,
        )
        # The allowed-note hook is the only host hook the post-tool note guard trusts; its definition comes from there,
        # built from the validated host list, never from a hook file.
        host = [(host_note_definition if hook.name == post_name and hook.type.value == "post_tool"  # noqa: F821 - launch.rs prepends vibe_post_tool_note.py
                 else ForeignHookDefinition)(
            name=hook.name, point=hook.type.value, command=hook.command, source="user",
            match=hook.match, timeout_s=hook.timeout, strict=hook.strict,
        ) for hook in managed]
        return [replace(hook, order=order) for order, hook in enumerate([*host, *definitions])]

    async def check_final_tool_arguments(selected, tool_call, context):
        # The harness forwards effective_arguments from one hook to the next.
        # Run the strict check once, on the arguments handed back to execution.
        ordinary = [(bid, handler) for bid, handler in selected if bid != managed_binding]
        check = next((handler for bid, handler in selected if bid == managed_binding), managed_check)
        async def run_managed(hook_input, hook_context):
            token = managed_invocation.set((hook_input, hook_context))
            try:
                return await check(hook_input, hook_context)
            finally:
                managed_invocation.reset(token)

        return await native_chain([*ordinary, (managed_binding, run_managed)], tool_call, context)

    config.load_hooks_from_fs = load_with_managed_hooks
    _runtime.load_hooks_from_fs = load_with_managed_hooks
    _runtime._foreign_hook_definitions = bind_with_managed_hooks
    _foreign_hooks._stdin_payload = payload_with_managed_turn
    _local_actions.run_pre_tool_call_hooks = check_final_tool_arguments
