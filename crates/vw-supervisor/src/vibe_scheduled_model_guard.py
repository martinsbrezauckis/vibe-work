"""Refuse scheduled turns that would overtake the chat's saved model choice.

The launcher supplies Core's private choice-store path. Only scheduled turn
admission is wrapped; native locking, settlement and occurrence accounting stay
in place, and a person's Send and session resume keep their native paths.
"""


def _scheduled_model_choice(session_id):
    import json
    import os
    from pathlib import Path

    path = os.environ.get("VW_SCHEDULE_MODEL_CHOICES")
    if not path:
        return None
    try:
        with Path(path).open(encoding="utf-8") as source:
            document = json.load(source)
        if document.get("version") != 1:
            raise ValueError("unsupported choice store")
        record = document["chats"].get(session_id, {})
        # An approved fallback is already the chat's expected choice in Core.
        choice = record.get("fallback") or record.get("pending") or record.get("remembered")
        if choice is not None and (
            not isinstance(choice, dict) or not isinstance(choice.get("alias"), str)
            or not choice["alias"]
            or any(not isinstance(choice.get(field, ""), str)
                   for field in ("name", "provider", "effort", "provider_key"))
        ):
            raise ValueError("invalid saved choice")
        return choice
    except FileNotFoundError:
        return None
    except (OSError, ValueError, TypeError, AttributeError, KeyError):
        raise ValueError(
            "The scheduled turn was not sent because its saved model choice could not be read."
        ) from None


def _route_blake3(data):
    """BLAKE3 over Core's canonical route JSON, including multi-chunk headers."""
    import struct

    iv = [0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
          0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19]
    permutation = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8]
    mask = 0xFFFFFFFF

    def rotate(value, count):
        return ((value >> count) | (value << (32 - count))) & mask

    def mix(state, a, b, c, d, x, y):
        state[a] = (state[a] + state[b] + x) & mask
        state[d] = rotate(state[d] ^ state[a], 16)
        state[c] = (state[c] + state[d]) & mask
        state[b] = rotate(state[b] ^ state[c], 12)
        state[a] = (state[a] + state[b] + y) & mask
        state[d] = rotate(state[d] ^ state[a], 8)
        state[c] = (state[c] + state[d]) & mask
        state[b] = rotate(state[b] ^ state[c], 7)

    def compress(cv, block, counter, length, flags):
        words = struct.unpack("<16I", block.ljust(64, b"\0"))
        state = cv + iv[:4] + [counter & mask, counter >> 32, length, flags]
        order = list(range(16))
        for _ in range(7):
            mix(state, 0, 4, 8, 12, words[order[0]], words[order[1]])
            mix(state, 1, 5, 9, 13, words[order[2]], words[order[3]])
            mix(state, 2, 6, 10, 14, words[order[4]], words[order[5]])
            mix(state, 3, 7, 11, 15, words[order[6]], words[order[7]])
            mix(state, 0, 5, 10, 15, words[order[8]], words[order[9]])
            mix(state, 1, 6, 11, 12, words[order[10]], words[order[11]])
            mix(state, 2, 7, 8, 13, words[order[12]], words[order[13]])
            mix(state, 3, 4, 9, 14, words[order[14]], words[order[15]])
            order = [order[index] for index in permutation]
        return ([state[index] ^ state[index + 8] for index in range(8)]
                + [state[index + 8] ^ cv[index] for index in range(8)])

    def chaining_value(output):
        return compress(*output)[:8]

    def chunk_output(chunk, counter):
        cv = iv
        blocks = [chunk[index:index + 64]
                  for index in range(0, len(chunk), 64)] or [b""]
        for index, block in enumerate(blocks):
            flags = (1 if index == 0 else 0)
            if index == len(blocks) - 1:
                return cv, block, counter, len(block), flags | 2
            cv = compress(cv, block, counter, len(block), flags)[:8]
        raise ValueError("empty route chunk")

    def tree_output(contents, first_chunk):
        if len(contents) <= 1024:
            return chunk_output(contents, first_chunk)
        chunks = (len(contents) + 1023) // 1024
        left_chunks = 1 << ((chunks - 1).bit_length() - 1)
        split = left_chunks * 1024
        left = chaining_value(tree_output(contents[:split], first_chunk))
        right = chaining_value(tree_output(contents[split:], first_chunk + left_chunks))
        return iv, struct.pack("<16I", *(left + right)), 0, 64, 4

    cv, block, counter, length, flags = tree_output(data, 0)
    result = compress(cv, block, counter, length, flags | 8)
    return struct.pack("<8I", *result[:8]).hex()


def _active_provider_key(config, model):
    """Recreate Core's provider_key from the route the pinned runtime uses."""
    import json
    import os

    try:
        providers = [row for row in config.providers if row.name == model.provider]
        if len(providers) != 1:
            return None
        provider = config.get_provider_for_model(model)
        if provider is not providers[0] or not provider.api_base:
            return None
        api_base = provider.api_base
        if model.provider == "mistral" and "VIBE_PROVIDERS" in os.environ:
            rows = json.loads(os.environ["VIBE_PROVIDERS"])
            matches = [row for row in rows if row["name"] == "mistral"]
            if len(matches) == 1 and matches[0]["backend"] == "mistral" \
                    and matches[0]["api_key_env_var"] == "MISTRAL_API_KEY":
                route = matches[0]["api_base"]
                if route == api_base and route.startswith("http://127.0.0.1:") \
                        and route.endswith("/v1"):
                    port = route[len("http://127.0.0.1:"):-len("/v1")]
                    if port.isascii() and port.isdigit() and 0 < int(port) <= 65535:
                        api_base = "vibe-work:mistral-proxy"
        headers = provider.extra_headers
        if not isinstance(headers, dict) or any(
                not isinstance(key, str) or not isinstance(value, str)
                for key, value in headers.items()):
            return None
        route = {
            "provider": model.provider, "api_base": api_base,
            "api_style": provider.api_style, "backend": provider.backend,
            "api_key_env_var": provider.api_key_env_var,
            "project_id": provider.project_id, "region": provider.region,
            "extra_headers": headers,
        }
        if any(not isinstance(value, str) for key, value in route.items()
               if key != "extra_headers"):
            return None
        encoded = json.dumps(route, sort_keys=True, ensure_ascii=False,
                             separators=(",", ":")).encode("utf-8")
        return _route_blake3(encoded)
    except (AttributeError, KeyError, TypeError, ValueError, UnicodeError):
        return None


def _require_scheduled_model(adapter):
    from vibe.app_server._projection import _route_facts

    if adapter is None:
        raise ValueError(
            "The scheduled turn was not sent because its saved model choice could not be checked."
        )
    choice = _scheduled_model_choice(adapter.session_id)
    config = adapter._context.config_orchestrator.config
    if choice is None:
        if config._missing_pin:
            raise ValueError(
                "The scheduled turn was not sent because its saved model is unavailable."
            )
        return
    model = config.get_active_model()
    matches = (
        model.alias == choice["alias"]
        and (not choice.get("name") or model.name == choice["name"])
        and (not choice.get("provider") or model.provider == choice["provider"])
        and (not choice.get("effort") or _route_facts(config, model).thinking == choice["effort"])
        and model.requires is None
    )
    key = choice.get("provider_key", "")
    if not key or len(key) != 64 \
            or any(char not in "0123456789abcdef" for char in key) \
            or _active_provider_key(config, model) != key:
        matches = False
    if not matches:
        raise ValueError(
            "The scheduled turn was not sent because the chat's saved model choice is not available yet."
        )


def _configuration_landed(adapter):
    """Whether the parent's written configuration has reached its Core and its child bindings.

    A model write sets the session override at once, so the saved-model check passes, but the
    derivation is only pushed (refreshing the inherited child bindings) when no turn runs. Until
    then the write is parked, and while a push is in flight the flag is already clear but the
    apply lock is held. The parked state is one flag with no record of what changed, so any parked
    change counts, and a child tick waits until the parent's next turn boundary lands it.
    Synchronous and lock-free: it only looks.
    """
    deferred = adapter._deferred
    return not deferred.parked and not deferred._applying.locked()


def install_scheduled_model_guard():
    require_guarded_vibe("scheduled-model guard")  # noqa: F821 - launcher prepends the version check
    from mistralai_vibe_local_harness.vibe._session import UnifiedHarnessSessionBackend
    from mistralai_vibe_local_harness.vibe._host import UnifiedHarnessSessionBackendHost
    from mistralai_vibe_local_harness.vibe._subagents._controller import ChildMessageResult

    async def start_scheduled_turn(self, params, loop_id, **kwargs):
        # Keep the native turn-start boundary: it lands parked configuration
        # while holding the same lock that excludes a concurrent model write.
        async with self._locked_turn_start():
            adapter = getattr(self._settle_configuration, "__self__", None)
            _require_scheduled_model(adapter)
            return await self._start_turn(params, scheduled_loop_id=loop_id, **kwargs)

    UnifiedHarnessSessionBackend.start_scheduled_turn = start_scheduled_turn

    original_child = UnifiedHarnessSessionBackendHost.message_idle_child
    if getattr(original_child, "_vw_saved_model_guard", False):
        return

    async def message_idle_child(self, root_session_id, child_session_id, message, *, content_meta=None):
        root = self._live_session(root_session_id)
        if root is not None:
            # The pinned adapter calls this only for child schedules, inside its
            # archive gate and about once a second, also while the parent runs a
            # turn. Only the saved-model check runs here. It is synchronous, so it
            # reads one state without an await, and it takes none of the parent's
            # turn-start lock, settle or lifecycle lock: those belong to the
            # parent's own turn starts, and a child tick holding them would delay
            # the person's Stop and Send and land a parked folder change mid-step.
            # A restore written while the parent is idle lands at once and refreshes
            # the inherited child bindings; one parked behind a running turn lands
            # at that turn's end, and until then the config shows the saved model
            # while the child bindings still hold the old one.
            adapter = getattr(root._settle_configuration, "__self__", None)
            try:
                _require_scheduled_model(adapter)
            except ValueError:
                # Native busy accounting keeps this occurrence due until restoration.
                return ChildMessageResult(outcome="busy")
            if not _configuration_landed(adapter):
                return ChildMessageResult(outcome="busy")
        return await original_child(
            self, root_session_id, child_session_id, message, content_meta=content_meta,
        )

    message_idle_child._vw_saved_model_guard = True
    UnifiedHarnessSessionBackendHost.message_idle_child = message_idle_child
