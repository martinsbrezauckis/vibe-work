"""Retain copies on chat deletion and preserve the earlier startup sweep.

Embedded by the launcher. Session deletion and holder release still run in
Vibe. Preserve archive and the earlier startup sweep, while keeping copies
that the newer delete and sweep paths would otherwise remove.
"""


def install_retained_worktree_guard():
    from contextvars import ContextVar
    import hashlib
    import inspect

    require_guarded_vibe("retained worktree guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from vibe.app_server import _background_worker
    from vibe.app_server._worktree_cleanup import WorktreeCleanup
    from vibe.app_server._worktree_deletion import DeletedSessionsWorktrees
    from vibe.app_server._worktree_finished import session_finished
    from vibe.app_server._worktree_housekeeping import WorktreeHousekeeping, has_managed_worktrees
    from vibe.app_server.server import AppServer
    from vibe.core.git.worktree import ManagedWorktree

    # Exact function source from the pinned wheel, including each signature.
    # inspect reads installed source with universal newlines on every platform.
    for owner, name, expected in (
        (AppServer, "_remove_deleted_worktrees",
         "7253f5d90595adc356dd0d3142236fc078713d1e7f051acda3b8e4d99bb3a4fc"),
        (AppServer, "_delete_session",
         "aa36c6bb153920e69f8f063b43d6a290e277c0455ab3218f307a26f29d23f33c"),
        (WorktreeHousekeeping, "schedule_reap",
         "f3a8cad89158b77eb2f236923a64ed2c6c3354362aae9db207fc7d44e301a722"),
        (WorktreeHousekeeping, "schedule_startup_sweep",
         "d97d125ba24dfd0d6eb1f83cec757597db8410048c2738bc96950d1fe52cd269"),
        (_background_worker, "_default_command",
         "4d56d106dd4a49f7944f04d83312d1df225fca561f47de3ca641431914b397df"),
        (WorktreeCleanup, "_targets",
         "d359cc3d243e68d185655bc86154976b37106ee36f2e079fe3af45b7a33af823"),
    ):
        method = getattr(owner, name, None)
        try:
            actual = hashlib.sha256(inspect.getsource(method.__code__).encode("utf-8")).hexdigest()
        except (AttributeError, OSError, TypeError):
            actual = None
        if actual != expected:
            raise SystemExit(f"vibe-work: unrecognized retained worktree guard target {owner.__name__}.{name}")

    command = _background_worker._default_command()
    if command[1:3] != ["-P", "-c"]:
        raise SystemExit("vibe-work: unrecognized worktree worker command")

    # The worker is an independent interpreter. Run the same worker entry point
    # after restoring the old sweep's eligibility rule. A per-copy archive reap
    # still uses Vibe's original target selection.
    worker_guard = """\
from vibe.app_server._worktree_cleanup import WorktreeCleanup
from vibe.core.git.worktree import ManagedWorktree
from vibe.core.git.worktree.record import WorktreeClaim

retained_copy_native_targets = WorktreeCleanup._targets

def retained_copy_sweep_targets(work):
    if work is not None:
        return retained_copy_native_targets(work)
    return tuple(
        ManagedWorktree(claim=claim)
        for claim in WorktreeClaim.all()
        if (record := claim.read()) is not None
        and (record.session_dirs or record.reap_requested)
    )

WorktreeCleanup._targets = staticmethod(retained_copy_sweep_targets)
"""

    def guarded_worker_command():
        return [*command[:-1], worker_guard + command[-1]]

    deleting = ContextVar("vw_deleting_chat", default=False)
    native_delete = AppServer._delete_session
    native_schedule = WorktreeHousekeeping.schedule_reap
    native_schedule_startup = WorktreeHousekeeping.schedule_startup_sweep

    def schedule_earlier_startup_sweep(self, *, delay_s=None):
        if delay_s is not None:
            return native_schedule_startup(self, delay_s=delay_s)
        # Match the earlier pre-serve check. A delayed initial sweep can pick
        # up copies first created and deleted in this same server process.
        if not self._closed and has_managed_worktrees():
            self.sweep()


    async def delete_keeping_worktrees(self, raw_params):
        # The native delete task inherits this context. Its teardown releases
        # holders as usual, including when the client disconnects mid-request.
        token = deleting.set(True)
        try:
            return await native_delete(self, raw_params)
        finally:
            deleting.reset(token)

    def schedule_archive_reap(self, cwd, *, trust_store=None):
        if deleting.get():
            return
        managed = ManagedWorktree.at(cwd)
        record = None if managed is None else managed.claim.read()
        if record is None:
            return
        # A normal close can queue work just before a delete. Only queue an
        # ordinary targeted reap once a saved archive makes it eligible.
        if record.reap_requested:
            return native_schedule(self, cwd, trust_store=trust_store)
        archived = False
        for folder in record.session_dirs:
            if not folder.is_dir():
                continue
            if not session_finished(folder) or not folder.is_dir():
                return
            archived = True
        if archived:
            return native_schedule(self, cwd, trust_store=trust_store)

    async def keep_deleted_worktrees(self, deleted):
        # Both ordinary and bulk chat deletes use this result to report any copies removed.
        return DeletedSessionsWorktrees()

    AppServer._delete_session = delete_keeping_worktrees
    AppServer._remove_deleted_worktrees = keep_deleted_worktrees
    WorktreeHousekeeping.schedule_reap = schedule_archive_reap
    WorktreeHousekeeping.schedule_startup_sweep = schedule_earlier_startup_sweep
    _background_worker._default_command = guarded_worker_command
