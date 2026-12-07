"""Retain copies on chat deletion and preserve the earlier startup sweep.

Embedded by the launcher. Session deletion and holder release still run in
Vibe. Preserve archive and the earlier startup sweep, while keeping copies
that the newer delete and sweep paths would otherwise remove.
"""


def install_retained_worktree_guard():
    import asyncio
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
    from vibe.core.git.worktree.record import WorktreeClaim
    from vibe.core.paths import WORKTREES_DIR
    from vibe.app_server.protocol import ProtocolErrorCode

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
        (WorktreeCleanup, "schedule",
         "24ac1fcb8f3dff5e2d58d209867f66f8621e62071459da32db7f5875fe07debc"),
        (WorktreeCleanup, "_complete",
         "91b7e4428764433245a29ad44eb911262222b5a0c6922a5211be42568d7f6e6a"),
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

# Ownership checks, applied to every reap (a delete-time one, an archive one
# and the startup sweep) in the worker, right before the copy is removed.
# Anything not provable keeps the copy for an inspected removal.
import os
import stat
import subprocess
from pathlib import Path
from vibe.core.paths import WORKTREES_DIR

def retained_copy_is_link(path):
    # A symlink, a Windows junction or any other reparse point; unreadable counts.
    try:
        info = os.lstat(path)
    except OSError:
        return True
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & 0x400)

def retained_copy_named_claim(cwd):
    # The claim the queued path itself names (bucket and name as written), when
    # it is the claim the path resolves to and neither folder is a link.
    path = Path(cwd)
    base = WORKTREES_DIR.path
    for candidate in (base, base.resolve()):
        try:
            parts = path.relative_to(candidate).parts
        except ValueError:
            continue
        if len(parts) < 2:
            return False
        claim = WorktreeClaim.locate(path)
        return (
            claim is not None
            and (claim.bucket, claim.name) == (parts[0], parts[1])
            and not retained_copy_is_link(candidate / parts[0])
            and not retained_copy_is_link(candidate / parts[0] / parts[1])
        )
    return False

def retained_copy_holds_ignored(root):
    # A reap snapshots with `git add --all`, which leaves ignored files out.
    result = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--others", "--ignored",
         "--exclude-standard", "--directory"],
        capture_output=True, timeout=60, stdin=subprocess.DEVNULL,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    return result.returncode != 0 or bool(result.stdout)

def retained_copy_holds_submodule(root):
    # A reap snapshot stores only a submodule's gitlink, never edits made inside
    # it, and the removal then deletes the nested working folder. Any indexed
    # submodule (mode 160000) keeps the copy for an inspected removal.
    result = subprocess.run(
        ["git", "-C", str(root), "ls-files", "-z", "--stage"],
        capture_output=True, timeout=60, stdin=subprocess.DEVNULL,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    return result.returncode != 0 or any(
        entry.startswith(b"160000 ") for entry in result.stdout.split(b"\\0")
    )

def retained_copy_holds_nested_git(root):
    # A reap snapshot stores a nested repository only as a gitlink to a commit
    # the outer store lacks, then the removal deletes its history and files. Any
    # `.git` folder or file below the copy's own root keeps the copy. Links are
    # never followed; an unreadable folder raises, and the caller keeps the copy.
    pending = [str(root)]
    while pending:
        folder = pending.pop()
        with os.scandir(folder) as entries:
            for entry in entries:
                if entry.name == ".git" and folder != str(root):
                    return True
                if entry.is_symlink():
                    continue
                if entry.is_dir(follow_symlinks=False):
                    if getattr(entry.stat(follow_symlinks=False), "st_file_attributes", 0) & 0x400:
                        continue
                    pending.append(entry.path)
    return False

def retained_copy_must_stay(managed):
    try:
        if retained_copy_is_link(managed.root):
            return True
        record = managed.claim.read()
        if record is None:
            return False
        folders = list(record.session_dirs)
        # A missing chat folder does not say whether that chat was deleted or
        # never ran, so a copy shared by several chats is not provably unused.
        if len({folder.name for folder in folders}) > 1 and any(not folder.exists() for folder in folders):
            return True
        return (
            # Cheapest decisive check first: an ignored file keeps the copy
            # without walking its (possibly huge) ignored trees for a nested repo.
            retained_copy_holds_ignored(managed.root)
            or retained_copy_holds_nested_git(managed.root)
            or retained_copy_holds_submodule(managed.root)
        )
    except Exception:
        return True

retained_copy_native_schedule = WorktreeCleanup.schedule
retained_copy_native_complete = WorktreeCleanup._complete

def retained_copy_schedule(self, cwd, **kwargs):
    if not retained_copy_named_claim(cwd):
        return
    return retained_copy_native_schedule(self, cwd, **kwargs)

def retained_copy_complete(self, managed, **kwargs):
    if retained_copy_must_stay(managed):
        return True
    return retained_copy_native_complete(self, managed, **kwargs)

WorktreeCleanup.schedule = retained_copy_schedule
WorktreeCleanup._complete = retained_copy_complete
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


    def unsaved_chat_copies(session_id):
        # The managed copies whose claim names only this chat and whose chat
        # folder never existed on disk: Vibe stores a chat at its first turn,
        # so these belong to a chat that never ran. A saved chat's copy and a
        # copy another chat also claims are kept; the worker rechecks both.
        # The path is built from the claim's bucket and name as written, so
        # the worker can tell an aliased folder from the claim it names.
        roots = []
        if not isinstance(session_id, str) or not session_id:
            return roots
        for claim in WorktreeClaim.all():
            try:
                record = claim.read()
                if record is None:
                    continue
                folders = list(record.session_dirs)
                if (
                    folders
                    and all(folder.name == session_id for folder in folders)
                    and not any(folder.exists() for folder in folders)
                ):
                    roots.append(WORKTREES_DIR.path / claim.bucket / claim.name)
            except Exception:
                continue
        return roots

    def reap_unsaved(server, roots):
        # Vibe's own targeted reap: it snapshots the copy to refs/vibe/reaped,
        # keeps the branch, and keeps a copy any other chat still claims or holds.
        housekeeping = getattr(getattr(server, "_host_handler", None), "_worktrees", None)
        if housekeeping is None:
            return
        for root in roots:
            native_schedule(housekeeping, root)

    def never_stored(error):
        # The answer Vibe 3.2.1 gives for a chat it never stored.
        return (
            getattr(error, "code", None) == ProtocolErrorCode.NOT_FOUND
            and "session_not_found" in f"{getattr(error, 'data', '')} {error}"
        )

    async def delete_keeping_worktrees(self, raw_params):
        # The native delete task inherits this context. Its teardown releases
        # holders as usual, including when the client disconnects mid-request.
        session_id = raw_params.get("sessionId") if isinstance(raw_params, dict) else None
        unsaved = await asyncio.to_thread(unsaved_chat_copies, session_id)
        token = deleting.set(True)
        settled = False
        try:
            result = await native_delete(self, raw_params)
            settled = True
            return result
        except Exception as error:
            settled = never_stored(error)
            raise
        finally:
            deleting.reset(token)
            # A chat Vibe never stored answers `not_found` before it reaches
            # its own cleanup, so the copy of such a chat is reaped here, once
            # the delete has completed or given that answer. Any other failure
            # leaves the copy alone.
            if unsaved and settled:
                await asyncio.to_thread(reap_unsaved, self, unsaved)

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
