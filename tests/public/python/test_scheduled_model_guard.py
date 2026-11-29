"""Pinned Vibe boundary: a due loop cannot spend on a different saved model.

The real session class supplies the scheduled and manual entrypoints. A tiny
turn body records dispatch, while a bound settle callback supplies the model
that Vibe selected after restart. Route digests are synthetic test values;
no account secret or external provider request is used.
"""

import asyncio
from contextlib import asynccontextmanager
import json
import os
import tempfile
from pathlib import Path
from types import MethodType, SimpleNamespace
import unittest
from unittest.mock import patch

from mistralai_vibe_local_harness.vibe._session import UnifiedHarnessSessionBackend

SOURCE = Path(__file__).resolve().parents[3] / "crates/vw-supervisor/src"
GUARD = SOURCE / "vibe_scheduled_model_guard.py"
MANUAL_START = UnifiedHarnessSessionBackend.start_turn
NATIVE_SCHEDULED_START = UnifiedHarnessSessionBackend.start_scheduled_turn
ROUTE_A_KEY = "d74c4c267a88dfd2139f1bcb893c9827b9fbd42365f2df7d5e8a1a14fe7abb85"
ROUTE_B_KEY = "7b2d79254d2726d924775002f2e4d1929aacaaf3afb819b5eca532cdb67c9e9f"
MISTRAL_PROXY_KEY = "ad0414fbb42234e558c8ccf908f65b0d17507acf58f86535252876c765531cb2"
LONG_ROUTE_KEY = "47fda16be86691eb062e667812858cff710fc207bbbaa5ecb470a98137ff0dbf"
if GUARD.exists():
    namespace = {}
    exec((SOURCE / "vibe_guard_versions.py").read_text(), namespace)
    exec(GUARD.read_text(), namespace)
    namespace["install_scheduled_model_guard"]()


class ModelConfig:
    def __init__(self, alias="glm", name="GLM", provider="zai"):
        self.model = SimpleNamespace(alias=alias, name=name, provider=provider, requires=None)
        self._missing_pin = ""
        self.providers = [SimpleNamespace(
            name=provider, api_base="https://route-b.example/v1",
            api_style="openai", backend="generic", api_key_env_var="ROUTE_KEY",
            project_id="", region="", extra_headers={},
        )]

    def get_active_model(self):
        return self.model

    def get_provider_for_model(self, model):
        return next(route for route in self.providers if route.name == model.provider)


class ScheduledGuard(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.previous = os.environ.get("VW_SCHEDULE_MODEL_CHOICES")
        self.addCleanup(self.restore_env)
        self.calls = []
        self.folder = tempfile.TemporaryDirectory(prefix="vw-scheduled-model-")
        self.addCleanup(self.folder.cleanup)
        self.choice_file = Path(self.folder.name) / "model-choices.json"
        self.config = ModelConfig()
        self.adapter = SimpleNamespace(
            config=self.config,
            config_orchestrator=SimpleNamespace(config=self.config),
            session_id="chat-one",
        )
        self.adapter._context = SimpleNamespace(
            config_orchestrator=SimpleNamespace(config=self.config),
        )
        self.session = object.__new__(UnifiedHarnessSessionBackend)
        self.session._session_id = "chat-one"

        async def settle(adapter):
            self.calls.append(("settled", adapter.config.model.alias))

        self.session._settle_configuration = MethodType(settle, self.adapter)

        @asynccontextmanager
        async def locked(session):
            await session._settle_configuration()
            yield

        async def start(session, params, *, scheduled_loop_id=None):
            self.calls.append(("sent", params, scheduled_loop_id))
            return "sent"

        # The guard imports route facts at the call site. Supply the projected
        # effort while retaining the real pinned session entrypoint.
        from vibe.app_server import _projection
        self.route_patch = patch.object(_projection, "_route_facts",
                                        lambda _config, _model: SimpleNamespace(thinking="low"))
        self.route_patch.start()
        self.addCleanup(self.route_patch.stop)
        self.lock_patch = patch.object(UnifiedHarnessSessionBackend, "_locked_turn_start", locked)
        self.start_patch = patch.object(UnifiedHarnessSessionBackend, "_start_turn", start)
        self.lock_patch.start()
        self.start_patch.start()
        self.addCleanup(self.start_patch.stop)
        self.addCleanup(self.lock_patch.stop)

    def restore_env(self):
        if self.previous is None:
            os.environ.pop("VW_SCHEDULE_MODEL_CHOICES", None)
        else:
            os.environ["VW_SCHEDULE_MODEL_CHOICES"] = self.previous

    def write_choice_document(self, raw):
        self.choice_file.write_text(raw, encoding="utf-8")
        os.environ["VW_SCHEDULE_MODEL_CHOICES"] = str(self.choice_file)

    def save(self, record, *, chat="chat-one"):
        self.write_choice_document(json.dumps({
            "version": 1, "chats": {chat: record},
        }))

    async def fire(self):
        return await self.session.start_scheduled_turn("prompt", "due-1")

    async def test_matching_saved_choice_fires_once_and_manual_entrypoint_is_unchanged(self):
        self.save({"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                               "effort": "low", "provider_key": ROUTE_B_KEY}})
        self.assertIs(UnifiedHarnessSessionBackend.start_turn, MANUAL_START)
        self.assertIsNotNone(NATIVE_SCHEDULED_START)
        self.assertEqual(await self.fire(), "sent")
        self.assertEqual(self.calls, [("settled", "glm"), ("sent", "prompt", "due-1")])
        print("SCHEDGUARD matching=one-dispatch manual=unchanged")

    async def test_changed_route_with_same_model_labels_refuses_before_dispatch(self):
        self.save({"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                               "effort": "low", "provider_key": ROUTE_A_KEY}})
        with self.assertRaisesRegex(ValueError, "(?i)model|choice|route"):
            await self.fire()
        self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
        print("SCHEDGUARD changed_route=refused dispatch=zero")

    async def test_unverifiable_route_refuses_before_dispatch(self):
        self.save({"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                               "effort": "low", "provider_key": ROUTE_B_KEY}})
        original = self.config.providers[0]
        refused = 0
        for providers in ([], [original, original]):
            with self.subTest(provider_count=len(providers)):
                self.config.providers = providers
                self.calls.clear()
                with self.assertRaisesRegex(ValueError, "(?i)model|choice|route"):
                    await self.fire()
                self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
                refused += 1
        self.assertEqual(refused, 2)
        print("SCHEDGUARD unverifiable_route=refused dispatch=zero")

    async def test_each_route_identity_field_refuses_a_changed_route(self):
        self.save({"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                               "effort": "low", "provider_key": ROUTE_B_KEY}})
        provider = self.config.providers[0]
        changes = (
            ("api_base", "https://route-c.example/v1"),
            ("api_style", "mistral"), ("backend", "other-backend"),
            ("api_key_env_var", "OTHER_KEY"), ("project_id", "different"),
            ("region", "west"), ("extra_headers", {"X-Route": "changed"}),
        )
        refused = 0
        for field, changed in changes:
            with self.subTest(field=field):
                original = getattr(provider, field)
                setattr(provider, field, changed)
                self.calls.clear()
                try:
                    with self.assertRaisesRegex(ValueError, "(?i)model|choice|route"):
                        await self.fire()
                    self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
                    refused += 1
                finally:
                    setattr(provider, field, original)
        self.assertEqual(refused, len(changes))
        print("SCHEDGUARD changed_route_fields=7-refused dispatch=zero")

    async def test_saved_choice_without_route_key_refuses_before_dispatch(self):
        refused = 0
        for key_field in ({}, {"provider_key": ""}):
            with self.subTest(key_field=key_field):
                self.save({"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                                       "effort": "low", **key_field}})
                self.calls.clear()
                with self.assertRaisesRegex(ValueError, "(?i)model|choice|route"):
                    await self.fire()
                self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
                refused += 1
        self.assertEqual(refused, 2)
        print("SCHEDGUARD missing_key=refused dispatch=zero")

    async def test_proxy_port_change_keeps_the_saved_route(self):
        self.config.model.provider = "mistral"
        provider = self.config.providers[0]
        provider.name = "mistral"
        provider.api_base = "http://127.0.0.1:19462/v1"
        provider.backend = "mistral"
        provider.api_key_env_var = "MISTRAL_API_KEY"
        self.save({"pending": {"alias": "glm", "name": "GLM", "provider": "mistral",
                               "effort": "low", "provider_key": MISTRAL_PROXY_KEY}})
        rows = [{"name": "mistral", "backend": "mistral",
                 "api_key_env_var": "MISTRAL_API_KEY", "api_base": provider.api_base}]
        with patch.dict(os.environ, {"VIBE_PROVIDERS": json.dumps(rows)}):
            self.assertEqual(await self.fire(), "sent")
        self.assertEqual(len([call for call in self.calls if call[0] == "sent"]), 1)
        print("SCHEDGUARD proxy_port=same-route dispatch=one")

    async def test_long_header_route_still_matches(self):
        self.config.providers[0].extra_headers = {"X-Custom": "x" * 1200}
        self.save({"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                               "effort": "low", "provider_key": LONG_ROUTE_KEY}})
        self.assertEqual(await self.fire(), "sent")
        self.assertEqual(len([call for call in self.calls if call[0] == "sent"]), 1)
        print("SCHEDGUARD long_route=one-dispatch")

    async def test_two_chats_keep_route_choices_separate_when_due_together(self):
        self.write_choice_document(json.dumps({"version": 1, "chats": {
            "chat-one": {"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                                      "effort": "low", "provider_key": ROUTE_A_KEY}},
            "chat-two": {"pending": {"alias": "glm", "name": "GLM", "provider": "zai",
                                      "effort": "low", "provider_key": ROUTE_B_KEY}},
        }}))
        other_adapter = SimpleNamespace(
            session_id="chat-two",
            _context=SimpleNamespace(config_orchestrator=SimpleNamespace(config=self.config)),
        )
        other = object.__new__(UnifiedHarnessSessionBackend)

        async def settle(adapter):
            self.calls.append(("settled", adapter.session_id))

        other._settle_configuration = MethodType(settle, other_adapter)
        refused, sent = await asyncio.gather(
            self.fire(), other.start_scheduled_turn("prompt-two", "due-2"),
            return_exceptions=True,
        )
        self.assertIsInstance(refused, ValueError)
        self.assertEqual(sent, "sent")
        self.assertEqual([call for call in self.calls if call[0] == "sent"],
                         [("sent", "prompt-two", "due-2")])
        print("SCHEDGUARD concurrent_chats=one-refused,one-sent")

    async def test_missing_mismatched_and_unknown_choices_refuse_before_turn(self):
        cases = [
            ("missing", {"version": 1, "chats": {
                "chat-one": {"pending": {"alias": "retired", "name": "Retired",
                                         "provider": "other", "effort": "low"}}}}),
            ("different", {"version": 1, "chats": {
                "chat-one": {"pending": {"alias": "large", "name": "Large",
                                         "provider": "mistral", "effort": "low"}}}}),
            ("unknown", {"version": 1, "chats": {
                "chat-one": {"pending": {"alias": "glm", "name": "GLM",
                                         "provider": "zai", "effort": "high"}}}}),
        ]
        refused = 0
        for label, document in cases:
            with self.subTest(label=label):
                self.write_choice_document(json.dumps(document))
                self.calls.clear()
                with self.assertRaisesRegex(ValueError, "(?i)model|choice|catalog"):
                    await self.fire()
                self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
                refused += 1
        self.assertEqual(refused, len(cases))
        print("SCHEDGUARD refused=missing,mismatch,unknown dispatch=zero")

    async def test_fallback_and_two_chats_use_their_own_saved_choices(self):
        self.write_choice_document(json.dumps({
            "version": 1, "chats": {
                "chat-one": {"pending": {"alias": "large", "effort": "low"},
                             "fallback": {"alias": "glm", "name": "GLM",
                                          "provider": "zai", "effort": "low",
                                          "provider_key": ROUTE_B_KEY}},
                "chat-two": {"pending": {"alias": "large", "name": "Large",
                                          "provider": "mistral", "effort": "low"}},
            },
        }))
        self.assertEqual(await self.fire(), "sent")
        self.assertEqual(len([call for call in self.calls if call[0] == "sent"]), 1)
        self.session._session_id = "chat-two"
        self.adapter.session_id = "chat-two"
        self.calls.clear()
        with self.assertRaises(ValueError):
            await self.fire()
        self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
        print("SCHEDGUARD fallback=accepted other_chat=refused")

    async def test_missing_store_preserves_native_choice_and_missing_pin_refuses(self):
        os.environ["VW_SCHEDULE_MODEL_CHOICES"] = str(self.choice_file)
        self.assertEqual(await self.fire(), "sent")
        self.assertEqual(len([call for call in self.calls if call[0] == "sent"]), 1)
        self.config._missing_pin = "retired"
        self.calls.clear()
        with self.assertRaisesRegex(ValueError, "(?i)model.*unavailable"):
            await self.fire()
        self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
        print("SCHEDGUARD absent_store=native missing_pin=refused")

    async def test_corrupt_saved_record_refuses_without_dispatch(self):
        for raw in ["{", "[]", json.dumps({"version": 1, "chats": {
            "chat-one": {"pending": {"alias": "", "effort": "low"}}}}),
            json.dumps({"version": 1, "chats": {
                "chat-one": {"pending": {"alias": "glm", "provider_key": 42}}}})]:
            with self.subTest(raw=raw):
                self.write_choice_document(raw)
                self.calls.clear()
                with self.assertRaises(ValueError):
                    await self.fire()
                self.assertEqual([call for call in self.calls if call[0] == "sent"], [])
        print("SCHEDGUARD corrupt=refused dispatch=zero")


if __name__ == "__main__":
    unittest.main()
