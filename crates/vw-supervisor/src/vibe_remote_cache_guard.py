"""Keep Vibe's remote caches (connector catalog, model catalog, organisation config, experiments) from freezing the
app server when a refresh is queued behind a fetch that has just finished.

An explicit picker read also retries an absent model catalog, so a connection that came back is noticed at the
next action without a restart. One fetch runs at a time: an action that finds one running waits for that one, and
every action waits at most two seconds. The fetch itself carries on in Vibe's own task and, once it answers, the
next action finds the catalog held.

Vibe's RemoteCache._after_flight waits with `while state.flight is not None: await shield(state.flight)`. Only the
fetch's done callback clears `state.flight`, and that callback runs from the event loop's ready queue. When the queued
refresh looks before it ran, `state.flight` is a finished task; awaiting a finished task returns at once without
yielding, so the loop spins for good and nothing else in the server ever runs again. The guard yields once in that
case, so the done callback runs and the wait ends; everything else stays Vibe's own code path.

Installed by the launcher; a Vibe outside the guarded list stops the start (vibe_guard_versions.py).
"""


def install_remote_cache_guard():
    import asyncio
    import contextlib

    require_guarded_vibe("remote cache refresh guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from vibe.core.utils.remote_cache import RemoteCache

    original_after_flight = RemoteCache._after_flight

    async def after_flight(self, key, state):
        # A check() during the wait can start another background one.
        while state.flight is not None:
            flight = state.flight
            with contextlib.suppress(Exception):
                await asyncio.shield(flight)
            if state.flight is flight:
                # Finished, but its done callback (the only thing that clears state.flight) has not run yet.
                await asyncio.sleep(0)
        # Upstream owns invalidation checks and the queued backoff decision.
        return await original_after_flight(self, key, state)

    RemoteCache._after_flight = after_flight

    from vibe.app_server._model_catalog_service import ModelCatalogService

    original_picker_refresh = ModelCatalogService.refreshed_for_picker

    async def refreshed_for_picker(self, key):
        if key is not None and await self.load(key) is None:
            cache = self._cache
            state = cache._state(key)
            if state.flight is None:
                # Read now, whatever a recent failure: Vibe's retry delay would hide a returned connection.
                cache._start(key, state, force=True)
            await cache.settled(key, timeout_s=2.0)
            return
        await original_picker_refresh(self, key)

    ModelCatalogService.refreshed_for_picker = refreshed_for_picker
