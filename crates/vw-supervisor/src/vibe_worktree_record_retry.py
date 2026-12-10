"""Retry a Windows claim-record replacement while a reader holds the old record."""


def install_worktree_record_retry():
    import hashlib
    import inspect
    import os
    import sys
    import tempfile
    import time
    from functools import wraps
    from pathlib import Path

    require_guarded_vibe("worktree record retry")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from vibe.core.git.worktree.record import WorktreeClaim

    original = WorktreeClaim._write_json
    try:
        actual = hashlib.sha256(inspect.getsource(original.__code__).encode("utf-8")).hexdigest()
    except (AttributeError, OSError, TypeError):
        actual = None
    if actual != "17b2bc4d35caa89a1c7e70c79c7d19d6570b5ae8c145fc1a9aeb4684845e661c":
        raise SystemExit("vibe-work: unrecognized worktree record retry target WorktreeClaim._write_json")

    @wraps(original)
    def write_json(self, filename, data):
        if sys.platform != "win32" or filename != "record.json":
            return original(self, filename, data)
        directory = self.directory
        directory.mkdir(parents=True, exist_ok=True)
        target = directory / filename
        temporary = None
        try:
            with tempfile.NamedTemporaryFile(mode="w", suffix=".json.tmp", dir=str(directory),
                                             delete=False, encoding="utf-8") as handle:
                temporary = Path(handle.name)
                handle.write(data.model_dump_json(indent=2))
                handle.flush()
                os.fsync(handle.fileno())
            # A local writer can still swap the claim directory for a junction during the retry wait.
            for attempt in range(20):
                try:
                    os.replace(temporary, target)
                    temporary = None
                    return
                except PermissionError as error:
                    if error.winerror not in (5, 32, 33) or attempt == 19:
                        raise
                    time.sleep(0.2)
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)

    WorktreeClaim._write_json = write_json
