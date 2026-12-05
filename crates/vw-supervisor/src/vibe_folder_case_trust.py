"""Use the operating system's folder identity when matching saved trust.

Embedded by the launcher. Literal paths retain their existing meaning. Only
existing directory aliases can share a decision, and the closest one wins.
"""


def install_folder_case_trust_guard():
    import hashlib
    import inspect
    import os
    from pathlib import Path

    require_guarded_vibe("folder case trust guard")  # noqa: F821 - launch.rs prepends vibe_guard_versions.py
    from vibe.core import trusted_folders as trust

    manager = trust.TrustedFoldersManager
    status = trust.WorkspaceTrustStatus
    for owner, name, expected in (
        (manager, "_closest_decision", "9168d9f3098eeaa4eeae9693da3a07eb42b22047d8a6a7f3e8c470536a73c378"),
        (manager, "trust_status", "cf3933f74cd3be5ac2e501f2e163af1aaf9e5ba16c6a3c1e101565e2ff2d7194"),
        (manager, "is_explicitly_untrusted", "7e48708ebedc5cac9336ad5480882dce142c1b358fd24a45be9cf2b0947c9fe6"),
        (trust, "_move", "9440ef8f11606e0cf6ca7bf521e1dab83da7a64f2f90ed9ac2188d318347b685"),
    ):
        method = getattr(owner, name, None)
        try:
            actual = hashlib.sha256(inspect.getsource(method.__code__).encode("utf-8")).hexdigest()
        except (AttributeError, OSError, TypeError):
            actual = None
        if actual != expected:
            raise SystemExit(f"vibe-work: unrecognized folder case trust guard target {owner.__name__}.{name}")

    native_move = trust._move

    def same_existing_directory(current, saved):
        if not current.is_absolute() or not saved.is_absolute():
            return False
        try:
            if not (current.is_dir() and saved.is_dir() and os.path.samefile(current, saved)):
                return False
            # A saved decision was resolved when granted. Editing a raw row
            # must leave an unrelated decision in place if that path now links to it.
            return not any(
                path.is_symlink() or path.is_junction()
                for directory in (current, saved)
                for path in (directory, *directory.parents)
            )
        except (OSError, ValueError):
            return False

    def listed(current, paths):
        return str(current) in paths or any(
            same_existing_directory(current, Path(path)) for path in paths
        )

    def closest_status(self, path, *, resolved=False):
        current = path if resolved else Path(self._normalize_path(path))
        ancestors = (current, *current.parents)
        scratch = trust._resolved_scratch_root(trust.SCRATCH_DIR.path)
        if trust._resolved_in_scratch_dir(current) or (
            scratch.is_dir() and any(same_existing_directory(folder, scratch) for folder in ancestors)
        ):
            return status.UNTRUSTED, current
        for folder in ancestors:
            # Preserve a directly granted session override. When saved aliases
            # conflict at one directory, keep the explicit untrust.
            if str(folder) in self._session_trusted:
                return status.SESSION, folder
            if listed(folder, self._untrusted):
                return status.UNTRUSTED, folder
            if listed(folder, self._session_trusted):
                return status.SESSION, folder
            if listed(folder, self._trusted):
                return status.TRUSTED, folder
        return None

    def closest_decision(self, path, *, resolved=False):
        decision = closest_status(self, path, resolved=resolved)
        if decision is None:
            return None
        selected, folder = decision
        return selected != status.UNTRUSTED, folder

    def trust_status(self, path):
        decision = closest_status(self, path)
        return status.UNTRUSTED if decision is None else decision[0]

    def is_explicitly_untrusted(self, path):
        return listed(Path(self._normalize_path(path)), self._untrusted)

    def move_decision(trusted, untrusted, entry, target):
        if target is not None:
            current = Path(entry)
            for paths in (trusted, untrusted):
                paths[:] = [
                    saved for saved in paths
                    if saved == entry or not same_existing_directory(current, Path(saved))
                ]
        # Vibe still owns the locked write and literal-row forget behavior.
        native_move(trusted, untrusted, entry, target)

    manager._closest_decision = closest_decision
    manager.trust_status = trust_status
    manager.is_explicitly_untrusted = is_explicitly_untrusted
    trust._move = move_decision
