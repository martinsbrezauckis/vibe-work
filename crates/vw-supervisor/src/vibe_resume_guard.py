"""Keep recovered root work and plugin changes behind the app's verified resume boundaries.

Installed by the app launcher only. Stop old work before resume answers; leave saved
plugin pins for the core's verified refresh before it admits new work; let a chat that
was cleared while its last turn was settling release its lease once that turn ends.
Mark model checkpoints that restore the model and effort already used by the chat.
"""


def install_restored_turn_guard():
    require_guarded_vibe("restored-turn guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from mistralai_vibe_local_harness.vibe._session import UnifiedHarnessSessionBackend

    async def interrupt_restored(self, runtime, recovered, turn_id, once_idle):
        del recovered

        async def after():
            if once_idle is not None:
                await once_idle()

        self._after_recovery = after
        # Native cancellation, idle configuration adoption and integration settlement stay together.
        await self._interrupt_core_turn(runtime, turn_id, reason="client interrupt")
        self._advance_watermark(runtime)

    UnifiedHarnessSessionBackend._continue_recovered_turn = interrupt_restored


def install_resumed_plugin_guard():
    require_guarded_vibe("resumed-plugin guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from vibe.app_server._unified_harness_backend_adapter import UnifiedHarnessBackendAdapter

    async def keep_saved_plugins(self):
        # Native resume/continue otherwise re-pin best-effort before answering. That hides
        # removed pins from the core's verified refresh and silently admits added roots.
        # Keep the restored catalogue until the core checks it under the chat lock and,
        # when needed, sends plugin/reload, verifies retirement and reopens the tools.
        # Explicit reload and deferred reload at a live turn boundary remain native.
        del self

    UnifiedHarnessBackendAdapter.reload_switched_plugins = keep_saved_plugins


def install_settled_session_release():
    require_guarded_vibe("settled-session release guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from mistralai_vibe_local_harness.vibe._session import UnifiedHarnessSessionBackend

    # Read, not assumed: a Vibe without the wrapped method or without the notice it sends stops the launch
    # with an AttributeError.
    reap, _notice = (
        UnifiedHarnessSessionBackend._reap_finished_turn_task,
        UnifiedHarnessSessionBackend._notify_work_state_changed,
    )

    def reap_and_notify(self, task):
        needs_notice = task in self._turn_tasks and task is not self._active_turn_task
        reap(self, task)
        if not needs_notice:
            return
        # A turn task that is no longer the active one (the final store settlement) ends without this
        # notice, so the Host never re-checks a session that detached while it ran: the session stays
        # open, idle and leased until the server restarts, and no other connection can open it again.
        # The notice only makes the Host apply its own eviction rule. That rule keeps a session with a
        # live process of its own, an unsettled failure or other unfinished turn work, and does NOT count
        # a running sub-agent: such a session is released and its sub-agent interrupted, as a plain
        # clear of an idle chat already does. Vibe sends the notice the same way at the end of every
        # active turn task.
        try:
            self._notify_work_state_changed()
        except Exception:
            import logging

            logging.getLogger("vibe-work").warning("work-state notice after a settled turn failed", exc_info=True)

    UnifiedHarnessSessionBackend._reap_finished_turn_task = reap_and_notify


def install_model_change_projection():
    require_guarded_vibe("model-change projection")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    import asyncio
    import logging
    from contextvars import ContextVar

    from mistralai_vibe_local_harness.vibe import _projection
    from mistralai_vibe_local_harness.vibe._session import UnifiedHarnessSessionBackend
    from mistralai_vibe_local_harness.vibe._storage import SessionPin
    from vibe.app_server._completion_facts import CatalogueSnapshot

    apply = UnifiedHarnessSessionBackend._apply_runtime_config_locked
    model_change_entry = _projection._model_change_entry
    compared_choice = ContextVar("compared_choice", default=None)

    def provisional_change(runtime, model, effort):
        for entry in reversed(runtime.projection.history.entries):
            kind = entry.get("type")
            if kind == "checkpoint" and entry.get("kind") == "model_change":
                details = entry.get("details")
                return (
                    isinstance(details, dict)
                    and details.get("model") == model
                    and details.get("previousReasoningEffort") == effort
                )
            if kind not in ("checkpoint", "notice"):
                break
        return False

    async def apply_config(self, runtime, core_config, local_config):
        model = local_config.active_model
        alias = local_config.active_model_alias
        effort = self.pin(SessionPin.REASONING_EFFORT)
        if not alias or alias != self.pin(SessionPin.ACTIVE_MODEL) or not effort:
            return await apply(self, runtime, core_config, local_config)
        saved_catalogue = self.pin(SessionPin.COMPLETION_CATALOGUE)
        catalogue = CatalogueSnapshot.from_pin(saved_catalogue) if saved_catalogue else None
        if catalogue is not None and catalogue.model != model.model:
            return await apply(self, runtime, core_config, local_config)
        confirmed = model.thinking == effort
        token = compared_choice.set((asyncio.current_task(), self.session_id, model.model, effort, confirmed))
        try:
            await apply(self, runtime, core_config, local_config)
            # Catalog reload can recover the pinned model before its effort.
            # Confirm that checkpoint when the exact choice has landed.
            if confirmed and provisional_change(runtime, model.model, effort):
                try:
                    await runtime.record_model_change(model.model)
                except Exception:
                    logging.getLogger("vibe-work").warning("model restore checkpoint failed", exc_info=True)
        finally:
            compared_choice.reset(token)

    def project_change(session_id, model, sequence, observed_at):
        entry = model_change_entry(session_id, model, sequence, observed_at)
        comparison = compared_choice.get()
        if comparison is not None and comparison[:3] == (asyncio.current_task(), session_id, model):
            effort, confirmed = comparison[3:]
            if confirmed:
                entry["details"]["matchesPreviousChoice"] = True
            else:
                entry["details"]["previousReasoningEffort"] = effort
        return entry

    UnifiedHarnessSessionBackend._apply_runtime_config_locked = apply_config
    _projection._model_change_entry = project_change
