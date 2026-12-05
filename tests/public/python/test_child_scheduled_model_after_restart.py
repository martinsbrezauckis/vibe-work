"""Persisted child schedules use the model the child would run after a restart.

The pinned Vibe store, adapter admission and child binding materializer run here.
A recording host replaces the provider turn, so no credential or model call occurs.
"""

import ast
import asyncio
from datetime import datetime, timezone
from functools import cache
from hashlib import sha256
import importlib.metadata
import inspect
import json
import os
from pathlib import Path
import tempfile
from textwrap import dedent
import time
from types import MethodType, SimpleNamespace
import unittest
from unittest.mock import patch

from mistralai_vibe_local_harness.protocol import RustHarnessConfig
from mistralai_vibe_local_harness.vibe._runtime_config import (
    LocalModelRoute, LocalRuntimeAdapterConfig,
)
from mistralai_vibe_local_harness.vibe._subagents._configuration import (
    child_config, resolve_subagent_configuration,
)
from mistralai_vibe_local_harness.vibe._subagents._controller import ChildMessageResult
from mistralai_vibe_local_harness.vibe._subagents._models import (
    DeclaredAgentTypeProfile, DeclaredCompletionRoute,
)
from mistralai_vibe_local_harness.vibe._session import UnifiedHarnessSessionBackend
from vibe.app_server._deferred_config import DeferredConfiguration
from vibe.app_server._unified_harness_backend_adapter import UnifiedHarnessBackendAdapter
from vibe.app_server._unified_scheduled_loops import UnifiedScheduledLoops
from mistralai_vibe_local_harness.vibe import _host as native_host, _session as native_session
from vibe.app_server import _projection, _unified_harness_backend_adapter as native_adapter

SOURCE = Path(__file__).resolve().parents[3] / "crates/vw-supervisor/src"
GUARD = Path(os.environ.get(
    "VW_TEST_SCHEDULE_GUARD_PATH", SOURCE / "vibe_scheduled_model_guard.py",
))
if GUARD.exists():
    namespace = {}
    exec((SOURCE / "vibe_guard_versions.py").read_text(), namespace)
    exec(GUARD.read_text(), namespace)
    namespace["install_scheduled_model_guard"]()


@cache
def constructor_fields(cls):
    """Find the fields the pinned class initializes directly on itself."""
    constructor = ast.parse(dedent(inspect.getsource(cls.__init__)))
    return {node.attr for node in ast.walk(constructor)
            if isinstance(node, ast.Attribute) and isinstance(node.ctx, ast.Store)
            and isinstance(node.value, ast.Name) and node.value.id == "self"}


class ModelConfig:
    def __init__(self, alias):
        self.model = SimpleNamespace(
            alias=alias, name=alias, provider="synthetic", requires=None,
        )
        self._missing_pin = ""
        self.providers = [SimpleNamespace(
            name="synthetic", api_base="http://127.0.0.1:1/v1",
            api_style="openai", backend="generic", api_key_env_var="TEST_KEY",
            project_id="", region="", extra_headers={},
        )]

    def get_active_model(self):
        return self.model

    def get_provider_for_model(self, model):
        return self.providers[0]


class CountingLock(asyncio.Lock):
    """A lock that counts how often anything took it."""

    def __init__(self):
        super().__init__()
        self.acquisitions = 0

    async def acquire(self):
        self.acquisitions += 1
        return await super().acquire()


class TitleConfig:
    """The session configuration a folder change is projected onto."""

    def __init__(self, workspace):
        self.workspace = workspace

    def with_workspace(self, workspace):
        return TitleConfig(workspace)


class RecordingSession(UnifiedHarnessSessionBackend):
    """A root session whose native turn-start boundary runs unchanged.

    Only the state that boundary reads is set. A pending folder change lands
    through recording hooks, so a test sees whether anything landed it.
    """

    def __init__(self, settle):
        self._session_id = "root"
        if "_client_tools" in constructor_fields(UnifiedHarnessSessionBackend):
            self._client_tools = native_session.SessionClientTools(self._session_id)
        self._discard_on_shutdown = None
        self._turn_start_lock = CountingLock()
        self._lifecycle_lock = CountingLock()
        self._settle_configuration = settle
        self._recovery_settlement = None
        self._after_recovery = None
        self._runtime = None
        self._mcp_runtime = None
        self._connector_runtime = None
        self._staged_workspace = None
        self._on_workspace_moved = None
        self._on_workspace_move_dropped = None
        self._title_config = TitleConfig("current")
        self._workspace = "current"
        self.running_turn = None
        self.landed_moves = []

    @property
    def active_turn_id(self):
        return self.running_turn

    async def _apply_local_config_locked(self, local_config):
        self.landed_moves.append(("applied", local_config.workspace))
        self._workspace = local_config.workspace

    async def reconfigure_subagents(self, adapter_config):
        self.landed_moves.append(("subagents", adapter_config.workspace))


class RecordingController:
    """Select the same child binding the native controller uses on reopen."""

    def __init__(self, record, bindings, dispatched):
        self.record = record
        self.bindings = bindings
        self.dispatched = dispatched
        # A test can hold the child inside its native open and send.
        self.opening = asyncio.Event()
        self.open_gate = None

    def child_binding(self, child_session_id):
        if child_session_id != self.record.child_session_id:
            return None
        return self.bindings.get(self.record.agent_type)

    async def message_idle_child(self, child_session_id, prompt, *, content_meta):
        assert child_session_id == "child"
        self.opening.set()
        if self.open_gate is not None:
            await self.open_gate.wait()
        binding = self.child_binding(child_session_id)
        assert binding is not None
        _, config = child_config(binding, child_session_id)
        self.dispatched.append((prompt, config.active_model.model, config.active_model.thinking))
        return ChildMessageResult(outcome="started")


class RecordingHost(native_host.UnifiedHarnessSessionBackendHost):
    def __init__(self, record, bindings):
        self.record = record
        self.dispatched = []
        self.controller = RecordingController(record, bindings, self.dispatched)
        self.session = None

    def child_session_records(self, root_session_id):
        assert root_session_id == "root"
        return [self.record]

    def _subagent_controller(self, root_session_id):
        assert root_session_id == "root"
        return self.controller

    def _live_session(self, root_session_id):
        assert root_session_id == "root"
        return self.session


class ChildScheduleFixture(unittest.IsolatedAsyncioTestCase):
    """A root with one persisted child loop that is due after a restart."""

    def setUp(self):
        pin = (Path(__file__).resolve().parents[3] / "tools/public/codegen/vibe.pin").read_text().strip()
        self.assertEqual(importlib.metadata.version("mistral-vibe"), pin)
        self.temp = tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR"))
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        route_patch = patch.object(
            _projection, "_route_facts", return_value=SimpleNamespace(thinking="low"),
        )
        route_patch.start()
        self.addCleanup(route_patch.stop)

    async def prepare(
        self, *, saved_model, runtime_model, child_model,
        declared_child=False, inherited_alias_missing=False,
        choice_mode="saved", child_thinking="low",
    ):
        """Restore the persisted child schedule of a root after a restart."""
        now = time.time()
        schedule = {
            "format": "vibe.scheduled-loops/v1",
            "loops": [{"id": "due", "interval_seconds": 30, "prompt": "Check again",
                       "next_fire_at": now - 1, "created_at": now - 40}],
        }
        path = self.root / "unified/child/scheduled-loops.json"
        path.parent.mkdir(parents=True)
        path.write_text(json.dumps(schedule))
        model_config = ModelConfig(runtime_model)
        provider_key = namespace["_active_provider_key"](
            model_config, model_config.get_active_model(),
        )
        self.assertEqual(len(provider_key), 64)
        choice = self.root / "model-choices.json"
        saved_document = {"version": 1, "chats": {
            "root": {"remembered": {"alias": saved_model, "effort": "low",
                                     "name": saved_model, "provider": "synthetic",
                                     "provider_key": provider_key}}
        }}
        if choice_mode == "no_root_record":
            choice.write_text(json.dumps({"version": 1, "chats": {}}))
        elif choice_mode == "invalid_store":
            choice.write_text(json.dumps({"version": 2, "chats": {}}))
        else:
            self.assertEqual(choice_mode, "saved")
            choice.write_text(json.dumps(saved_document))
        environment = patch.dict(os.environ, {"VW_SCHEDULE_MODEL_CHOICES": str(choice)})
        environment.start()
        self.addCleanup(environment.stop)

        core = RustHarnessConfig.model_validate({
                "task_id": "root", "system_instructions": "Synthetic test",
                "settings": {"turn": {}, "context": {"compaction": {"mode": "disabled"},
                    "model_facts": {"context_window": 4096, "compaction_threshold": 3000,
                        "compaction_threshold_max": 3500, "input_modalities": ["text"],
                        "image_cost": {"kind": "fixed", "tokens": 1}}},
                    "tools": {"programmatic": {"max_effects": 10, "max_operations": 10,
                        "max_elapsed_ms": 1000, "max_sleep_ms": 1000},
                        "subagents": {"mode": "enabled"},
                        "background_processes": {"mode": "disabled"},
                        "command_environment": {"mode": "disabled"},
                        "large_output": {"mode": "disabled"}}},
            })
        runtime = LocalRuntimeAdapterConfig(
            model=runtime_model, thinking="low",
            active_model=LocalModelRoute(model=runtime_model, thinking="low"),
            active_model_alias=(None if inherited_alias_missing else runtime_model),
            provider="synthetic", backend="generic", api_style="openai",
            base_url="http://127.0.0.1:1/v1",
        )
        resolved = resolve_subagent_configuration(core, runtime, materialization_root=self.root)
        agent_type = None
        profile = None
        if declared_child or child_model is not None:
            agent_type = "declared-worker"
            profile = DeclaredAgentTypeProfile(
                agent_type=agent_type, description="Synthetic worker",
                profile_path="/synthetic/worker.md", authority_digest="synthetic",
                completion=(DeclaredCompletionRoute(
                    model=LocalModelRoute(model=child_model, thinking=child_thinking),
                ) if child_model is not None else None),
            )
            resolved = native_host._extend_subagent_bindings(
                resolved, runtime, SimpleNamespace(
                    agent_profiles=(profile,), rejected_agent_types=(),
                    agent_permission_resolvers={},
                ),
            )
        record = SimpleNamespace(
            child_session_id="child", agent_name="worker", agent_type=agent_type,
            state=SimpleNamespace(type="idle")
        )
        host = RecordingHost(record, resolved.bindings)
        binding = host.controller.child_binding("child")
        self.assertIsNotNone(binding)
        self.assertEqual(
            binding.adapter_config.active_model_alias,
            None if child_model is not None or inherited_alias_missing else runtime_model,
        )
        adapter = object.__new__(UnifiedHarnessBackendAdapter)
        adapter._storage_root = str(self.root)
        settles = []

        async def settle(_adapter):
            settles.append("settle")

        adapter._settle_configuration = MethodType(settle, adapter)
        adapter._session = RecordingSession(adapter._settle_configuration)
        host.session = adapter._session
        if "_turn_starts" in constructor_fields(UnifiedHarnessBackendAdapter):
            adapter._turn_starts = native_adapter.TurnStartGate(
                runtime_boundary=lambda: adapter._session.turn_admission_boundary(),
            )
        adapter._context = SimpleNamespace(
            session_logging_enabled=True,
            config_orchestrator=SimpleNamespace(config=model_config),
        )
        adapter._host = host
        adapter._child_scheduled_loops_lock = asyncio.Lock()
        adapter._child_scheduled_loops = {}
        adapter._metadata = None
        adapter._defer_event_flush = False
        adapter._relocation_active = False
        adapter._scheduled_loops = UnifiedScheduledLoops(
            self.root / "unified/root/scheduled-loops.json", persistent=lambda: True,
        )
        adapter._publish_notice = lambda *args, **kwargs: None

        adapter._archive_gate = asyncio.Lock()
        await adapter._restore_child_scheduled_loops()
        self.assertEqual(len(adapter._child_scheduled_loops), 1)
        self.assertEqual((await adapter._child_scheduled_loops["child"].list())[0].id, "due")
        fixture = SimpleNamespace(
            adapter=adapter, host=host, session=adapter._session, settles=settles,
            model_config=model_config, core=core, profile=profile, choice=choice,
            saved_document=saved_document, saved_model=saved_model,
            invalid_store=choice_mode == "invalid_store", pushes=[],
            push_started=asyncio.Event(), push_gate=None,
        )

        async def derive():
            # What the pinned adapter derives from its config when a change is applied.
            alias = model_config.get_active_model().alias
            landed = LocalRuntimeAdapterConfig(
                model=alias, thinking="low",
                active_model=LocalModelRoute(model=alias, thinking="low"),
                active_model_alias=alias, provider="synthetic",
                backend="generic", api_style="openai",
                base_url="http://127.0.0.1:1/v1",
            )
            bindings = resolve_subagent_configuration(
                core, landed, materialization_root=self.root,
            )
            if profile is not None:
                bindings = native_host._extend_subagent_bindings(
                    bindings, landed, SimpleNamespace(
                        agent_profiles=(profile,), rejected_agent_types=(),
                        agent_permission_resolvers={},
                    ),
                )
            return bindings

        async def push(bindings):
            # The parent's apply_config: Core takes the settings and the child bindings follow.
            fixture.push_started.set()
            if fixture.push_gate is not None:
                await fixture.push_gate.wait()
            host.controller.bindings = bindings.bindings
            fixture.pushes.append("push")

        adapter._deferred = DeferredConfiguration(
            derive=derive, push=push, adopt=lambda _derivation: None,
            turn_running=lambda: adapter._session.active_turn_id is not None,
        )
        fixture.deferred = adapter._deferred
        return fixture

    async def restore_parent_model(self, fixture):
        """Core's restore of the saved model, taken the way the pinned server takes a write.

        The session override (the adapter's config) changes at once. The derivation that
        refreshes the parent's Core and the child bindings is pushed only while no turn runs,
        and is parked until the turn's boundary otherwise.
        """
        if fixture.invalid_store:
            fixture.choice.write_text(json.dumps(fixture.saved_document))
        fixture.model_config.model = SimpleNamespace(
            alias=fixture.saved_model, name=fixture.saved_model,
            provider="synthetic", requires=None,
        )
        await fixture.deferred.apply_when_idle()

    async def end_parent_turn(self, fixture):
        """The parent's turn ends: its boundary lands what was parked."""
        fixture.session.running_turn = None
        await fixture.deferred.settle()

    def bound_model(self, fixture):
        """The model the child binding would send on right now."""
        _, config = child_config(
            fixture.host.controller.child_binding("child"), "child",
        )
        return config.active_model.model

    async def dispatch(
        self, *, saved_model, runtime_model, child_model,
        declared_child=False, inherited_alias_missing=False, recover=False,
        choice_mode="saved", concurrent_root=False, child_thinking="low",
    ):
        fixture = await self.prepare(
            saved_model=saved_model, runtime_model=runtime_model,
            child_model=child_model, declared_child=declared_child,
            inherited_alias_missing=inherited_alias_missing,
            choice_mode=choice_mode, child_thinking=child_thinking,
        )
        adapter, host = fixture.adapter, fixture.host
        if concurrent_root:
            archive_held = asyncio.Event()
            child_started = asyncio.Event()

            async def root_schedule_boundary():
                async with adapter._archive_gate:
                    archive_held.set()
                    await child_started.wait()
                    async with adapter._session._locked_turn_start():
                        pass

            async def child_schedule_boundary():
                await archive_held.wait()
                child_started.set()
                await adapter._fire_due_child_loops()

            await asyncio.wait_for(asyncio.gather(
                root_schedule_boundary(), child_schedule_boundary(),
            ), timeout=2)
        else:
            await adapter._fire_due_child_loops()
        if recover:
            self.assertEqual(host.dispatched, [], "saved parent choice keeps occurrence due")
            due = await adapter._child_scheduled_loops["child"].due()
            self.assertIsNotNone(due)
            await self.restore_parent_model(fixture)
            await adapter._fire_due_child_loops()
        self.assertEqual(len(host.dispatched), 1)
        scheduled_after = (await adapter._child_scheduled_loops["child"].list())[0]
        self.assertEqual(scheduled_after.id, "due")
        self.assertGreater(scheduled_after.next_fire_at, time.time())
        await adapter._fire_due_child_loops()
        self.assertEqual(len(host.dispatched), 1, "one recovered occurrence fires once")
        return host.dispatched[0]


class RecordingConstructorState(ChildScheduleFixture):
    async def test_pinned_constructors_add_no_unreviewed_state(self):
        fixture = await self.prepare(saved_model="saved", runtime_model="saved", child_model=None)
        # The doubles only initialize state used by these scenarios. Pin the omitted names so
        # runtime constructor changes prompt a review before the doubles can drift again.
        expected = {
            "3.1.5": (
                "0110e1f91d8a48b5edc5465fb3ce4b954884b9db85f1fe51d0d60aba13db6bf3",
                "4f02c48b5ee82ea0eb4f96dc5efef1bbc65b0bd3e3be7377c4cfdd9600388306",
            ),
            "3.2.1": (
                "6ce5793cfce36016780a46db8509835ea7f7c163cc4ca5dac149a05b9a208a41",
                "9fac16dc36d86fcf963163b9f7905adeca77d752dde10639ecf8403abe78e6ce",
            ),
        }[importlib.metadata.version("mistral-vibe")]
        for (cls, recording), baseline in zip((
            (UnifiedHarnessSessionBackend, fixture.session),
            (UnifiedHarnessBackendAdapter, fixture.adapter),
        ), expected, strict=True):
            with self.subTest(runtime_class=cls.__name__):
                omitted = sorted(constructor_fields(cls) - vars(recording).keys())
                digest = sha256("\n".join(omitted).encode()).hexdigest()
                self.assertEqual(digest, baseline, f"Review constructor state on {cls.__name__}: {omitted}")


class RestoredChildSchedule(ChildScheduleFixture):
    async def test_inherited_child_uses_saved_parent_model_after_restart(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="old", child_model=None, recover=True,
        )
        self.assertEqual(dispatched, ("Check again", "saved", "low"))

    async def test_declared_child_uses_its_own_model_after_restart(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="old", child_model="declared",
            recover=True,
        )
        self.assertEqual(dispatched, ("Check again", "declared", "low"))

    async def test_declared_child_may_use_stale_parent_model_as_its_own(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="old", child_model="old",
            recover=True,
        )
        self.assertEqual(dispatched, ("Check again", "old", "low"))

    async def test_declared_child_keeps_its_own_thinking_after_parent_restore(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="old", child_model="declared",
            child_thinking="high", recover=True,
        )
        self.assertEqual(dispatched, ("Check again", "declared", "high"))

    async def test_inherited_child_with_matching_saved_model_runs_once(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="saved", child_model=None,
        )
        self.assertEqual(dispatched, ("Check again", "saved", "low"))

    async def test_named_child_without_completion_inherits_saved_model(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="old", child_model=None,
            declared_child=True, recover=True,
        )
        self.assertEqual(dispatched, ("Check again", "saved", "low"))

    async def test_inherited_child_without_alias_still_waits_for_saved_model(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="old", child_model=None,
            inherited_alias_missing=True, recover=True,
        )
        self.assertEqual(dispatched, ("Check again", "saved", "low"))

    async def test_missing_chat_choice_uses_current_model(self):
        dispatched = await self.dispatch(
            saved_model="old", runtime_model="old", child_model=None,
            choice_mode="no_root_record",
        )
        self.assertEqual(dispatched, ("Check again", "old", "low"))

    async def test_invalid_choice_store_keeps_occurrence_due_until_repaired(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="saved", child_model=None,
            choice_mode="invalid_store", recover=True,
        )
        self.assertEqual(dispatched, ("Check again", "saved", "low"))

    async def test_guard_install_twice_keeps_due_child_until_restore(self):
        namespace["install_scheduled_model_guard"]()
        namespace["install_scheduled_model_guard"]()
        dispatched = await asyncio.wait_for(self.dispatch(
            saved_model="saved", runtime_model="old", child_model=None,
            recover=True,
        ), timeout=2)
        self.assertEqual(dispatched, ("Check again", "saved", "low"))

    async def test_concurrent_root_archive_and_child_schedule_complete(self):
        dispatched = await self.dispatch(
            saved_model="saved", runtime_model="saved", child_model=None,
            concurrent_root=True,
        )
        self.assertEqual(dispatched, ("Check again", "saved", "low"))


class ChildTickLeavesParentAlone(ChildScheduleFixture):
    """A child tick checks the saved model and touches nothing else of the parent.

    Child ticks fire about once a second, also while the parent runs a turn. The
    parent's turn-start boundary, its settle and its internal lock belong to the
    parent's own turn starts: a child tick that took them would land a pending
    folder change in the middle of a step, repeat the settle while it waits, and
    hold up the person's Stop and queued Send.
    """

    def stage_folder_change(self, session):
        landed = []

        async def on_moved(workspace):
            landed.append(workspace)

        session._staged_workspace = "elsewhere"
        session._on_workspace_moved = on_moved
        return landed

    def assert_parent_untouched(self, fixture, lifecycle_acquisitions=0):
        session = fixture.session
        self.assertEqual(fixture.settles, [], "a child tick ran the parent's settle")
        self.assertEqual(session._turn_start_lock.acquisitions, 0)
        self.assertEqual(session._lifecycle_lock.acquisitions, lifecycle_acquisitions)
        self.assertEqual(session.landed_moves, [])

    async def test_running_child_open_holds_no_parent_lock_during_a_parent_turn(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="saved", child_model=None,
        )
        session, controller = fixture.session, fixture.host.controller
        session.running_turn = "turn-1"
        controller.open_gate = asyncio.Event()
        tick = asyncio.create_task(fixture.adapter._fire_due_child_loops())
        order = []

        async def parent_stop():
            async with session._lifecycle_lock:
                order.append("stop")

        async def parent_queued_send():
            async with session._lifecycle_lock:
                order.append("send")

        try:
            await asyncio.wait_for(controller.opening.wait(), 2)
            # The child is inside its native open and send; the parent's Stop and
            # queued Send must complete while it still is.
            await asyncio.wait_for(
                asyncio.gather(parent_stop(), parent_queued_send()), 1,
            )
            self.assertFalse(tick.done(), "the child finished before Stop and Send")
            self.assertFalse(session._turn_start_lock.locked())
            self.assertFalse(session._lifecycle_lock.locked())
        except asyncio.TimeoutError:
            self.fail("the parent's Stop or queued Send waited for the child's open")
        finally:
            controller.open_gate.set()
            await tick
        self.assertEqual(sorted(order), ["send", "stop"])
        self.assertEqual(len(fixture.host.dispatched), 1)
        # Only the simulated Stop and Send took the lifecycle lock.
        self.assert_parent_untouched(fixture, lifecycle_acquisitions=2)

    async def test_pending_folder_change_is_not_landed_by_a_child_tick(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="saved", child_model=None,
        )
        landed = self.stage_folder_change(fixture.session)
        fixture.session.running_turn = "turn-1"
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(len(fixture.host.dispatched), 1)
        self.assertEqual(landed, [])
        self.assertEqual(fixture.session._staged_workspace, "elsewhere")
        self.assert_parent_untouched(fixture)

    async def test_waiting_child_tick_leaves_a_pending_folder_change_alone(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="old", child_model=None,
        )
        landed = self.stage_folder_change(fixture.session)
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [])
        self.assertEqual(landed, [])
        self.assertEqual(fixture.session._staged_workspace, "elsewhere")
        self.assert_parent_untouched(fixture)

    async def test_failing_folder_change_does_not_cost_the_child_its_tick(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="saved", child_model=None,
        )

        async def refused(_workspace):
            raise RuntimeError("the new folder could not be used")

        fixture.session._staged_workspace = "elsewhere"
        fixture.session._on_workspace_moved = refused
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(len(fixture.host.dispatched), 1)
        self.assertEqual(fixture.session._staged_workspace, "elsewhere")

    async def test_waiting_child_tick_never_runs_the_parent_settle(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="old", child_model=None,
        )
        loops = fixture.adapter._child_scheduled_loops["child"]
        due_before = await loops.due()
        for _ in range(5):
            await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [])
        self.assertEqual(await loops.due(), due_before, "the due occurrence is kept")
        self.assert_parent_untouched(fixture)
        # The tick holds nothing while it waits.
        self.assertFalse(fixture.session._turn_start_lock.locked())
        self.assertFalse(fixture.session._lifecycle_lock.locked())
        self.assertFalse(fixture.adapter._archive_gate.locked())
        await self.restore_parent_model(fixture)
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(len(fixture.host.dispatched), 1)
        self.assertEqual(fixture.host.dispatched[0], ("Check again", "saved", "low"))
        self.assert_parent_untouched(fixture)

    async def test_archived_parent_never_reaches_the_guard(self):
        # The saved model matches, so only the archive path can explain "no dispatch".
        fixture = await self.prepare(
            saved_model="saved", runtime_model="saved", child_model=None,
        )
        loops = fixture.adapter._child_scheduled_loops["child"]
        due = await loops.due()
        self.assertIsNotNone(due)
        fixture.adapter._metadata = SimpleNamespace(
            archived_at=datetime.now(timezone.utc).isoformat(),
        )
        await fixture.adapter._fire_due_child_loops()
        self.assertFalse(fixture.host.controller.opening.is_set())
        self.assertEqual(fixture.host.dispatched, [])
        self.assertIsNone(await loops.due(), "the archive path consumed the occurrence")
        self.assertGreater((await loops.list())[0].next_fire_at, time.time())
        self.assert_parent_untouched(fixture)

    async def test_cancelled_waiting_tick_leaves_no_parent_lock_behind(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="saved", child_model=None,
        )
        fixture.host.controller.open_gate = asyncio.Event()
        tick = asyncio.create_task(fixture.adapter._fire_due_child_loops())
        await asyncio.wait_for(fixture.host.controller.opening.wait(), 2)
        tick.cancel()
        with self.assertRaises(asyncio.CancelledError):
            await tick
        self.assertFalse(fixture.session._turn_start_lock.locked())
        self.assertFalse(fixture.session._lifecycle_lock.locked())
        self.assertFalse(fixture.adapter._archive_gate.locked())


class ChildTickWaitsForParentConfiguration(ChildScheduleFixture):
    """A restore the parent has written but not yet applied does not release an inherited child.

    A model write sets the adapter's session override at once, so the saved-model check passes,
    while the parent's Core and the child bindings are refreshed only when the derivation is
    pushed: parked while a turn runs, in flight while the push runs. The pinned server leaves the
    config ahead of the bindings in both states, and an inherited child sent then runs on the old
    model.
    """

    async def test_restore_parked_behind_a_running_turn_holds_the_child_until_it_ends(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="old", child_model=None,
        )
        fixture.session.running_turn = "turn-1"
        await self.restore_parent_model(fixture)
        self.assertTrue(fixture.deferred.parked)
        self.assertEqual(fixture.model_config.get_active_model().alias, "saved")
        self.assertEqual(self.bound_model(fixture), "old")
        loops = fixture.adapter._child_scheduled_loops["child"]
        due = await loops.due()
        for _ in range(3):
            await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [], "sent on the old binding")
        self.assertEqual(await loops.due(), due, "the occurrence stays due")
        self.assertFalse(fixture.session._turn_start_lock.locked())
        self.assertFalse(fixture.session._lifecycle_lock.locked())
        await self.end_parent_turn(fixture)
        self.assertEqual(self.bound_model(fixture), "saved")
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [("Check again", "saved", "low")])
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(len(fixture.host.dispatched), 1, "fires exactly once")

    async def test_restore_still_being_applied_holds_the_child(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="old", child_model=None,
        )
        fixture.push_gate = asyncio.Event()
        applying = asyncio.create_task(self.restore_parent_model(fixture))
        try:
            await asyncio.wait_for(fixture.push_started.wait(), 2)
            # The flag is already clear while the push is in flight.
            self.assertFalse(fixture.deferred.parked)
            self.assertEqual(self.bound_model(fixture), "old")
            await fixture.adapter._fire_due_child_loops()
            self.assertEqual(fixture.host.dispatched, [], "sent while the push was in flight")
        finally:
            fixture.push_gate.set()
            await applying
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [("Check again", "saved", "low")])

    async def test_any_parked_change_holds_the_child_until_it_lands(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="saved", child_model=None,
        )
        # The parked record is one flag: it cannot tell a folder change from a model change.
        fixture.deferred.park()
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [])
        await fixture.deferred.settle()
        self.assertFalse(fixture.deferred.parked)
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [("Check again", "saved", "low")])

    async def test_child_with_its_own_model_is_not_delayed_when_nothing_is_parked(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="saved", child_model="declared",
        )
        self.assertFalse(fixture.deferred.parked)
        self.assertEqual(self.bound_model(fixture), "declared")
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [("Check again", "declared", "low")])

    async def test_idle_restore_lands_before_the_child_fires(self):
        fixture = await self.prepare(
            saved_model="saved", runtime_model="old", child_model=None,
        )
        await self.restore_parent_model(fixture)
        self.assertFalse(fixture.deferred.parked)
        self.assertEqual(self.bound_model(fixture), "saved")
        await fixture.adapter._fire_due_child_loops()
        self.assertEqual(fixture.host.dispatched, [("Check again", "saved", "low")])


if __name__ == "__main__":
    unittest.main()
