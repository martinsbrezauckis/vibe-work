"""Keep the app-owned bundled plugin enabled while respecting every other native switch.

Embedded by the launcher and read-only inventory. The trusted root comes from app launch
arguments, never a plugin name or user config. A shadow/collision is refused with recovery steps.
A plugin Vibe left out only because one of its files is held open by another program (a virus scanner, for
example) is not a collision: the chat starts without it and the core's re-pin brings it back once the file is free.
"""


def _issue_inside(result, folder):
    """Whether Vibe reported a problem for the plugin folder itself or a file in it."""
    from pathlib import Path

    for issue in getattr(result, "issues", None) or ():
        try:
            where = Path(issue.file).resolve()
        except (AttributeError, OSError, TypeError, ValueError):
            continue
        if where == folder or folder in where.parents:
            return True
    return False


def _plugin_file_unreadable(folder):
    """Whether a regular file of the plugin folder cannot be opened for reading right now (held, or no access).

    Only regular files count: links, Windows junctions, FIFOs and devices are skipped, never followed or opened,
    so a special entry can neither make the plugin look held nor block the probe.
    """
    import os
    import stat

    def opener(path, flags):
        return os.open(path, flags | getattr(os, "O_NONBLOCK", 0) | getattr(os, "O_NOFOLLOW", 0))

    pending = [folder]
    while pending:
        try:
            entries = list(os.scandir(pending.pop()))
        except OSError:
            return True
        for entry in entries:
            try:
                info = entry.stat(follow_symlinks=False)
                if entry.is_symlink() or getattr(entry, "is_junction", lambda: False)():
                    continue
            except OSError:
                return True
            if stat.S_ISDIR(info.st_mode):
                pending.append(entry.path)
            elif stat.S_ISREG(info.st_mode):
                try:
                    with open(entry.path, "rb", opener=opener) as handle:
                        handle.read(1)
                except OSError:
                    return True
    return False


def install_bundled_plugin_guard(roots=None, *, refuse_missing=True):
    # Checked against the plugin switch internals (`_enablement.is_required_plugin`, `PluginResolver.resolve`).
    require_guarded_vibe("bundled plugin guard")  # noqa: F821 - prepended vibe_guard_versions.py
    from functools import wraps
    from pathlib import Path
    import sys
    from vibe.core.plugins import _enablement
    from vibe.core.plugins._native import PluginResolver
    from vibe.core.skills.models import SkillScope

    if roots is None:
        roots = [sys.argv[index + 1] for index, arg in enumerate(sys.argv[:-1])
                 if arg == "--additional-builtin-plugin-root"]
    parents = {Path(root).resolve() for root in roots if (Path(root) / "vw" / "plugin.json").is_file()}
    protected = {root / "vw" for root in parents}
    if not protected:
        return
    required = _enablement.is_required_plugin
    resolve = PluginResolver.resolve

    def is_bundled(plugin):
        return plugin.name == "vw" and plugin.scope == SkillScope.BUILTIN and plugin.root.resolve() in protected

    def is_required(plugin):
        return is_bundled(plugin) or required(plugin)

    @wraps(resolve)
    def checked(self):
        result = resolve(self)
        expected = {Path(root).resolve() / "vw" for root in self._builtin_roots if Path(root).resolve() in parents}
        if refuse_missing and expected and not any(is_bundled(plugin) for plugin in result.plugins):
            # Dropped, not displaced: no other plugin took the name, Vibe named a problem inside the bundled
            # folder, and one of that folder's own files cannot be read.
            if not any(plugin.name == "vw" for plugin in result.plugins) and any(
                _issue_inside(result, root) and _plugin_file_unreadable(root) for root in expected
            ):
                sys.stderr.write("Vibe Work: the bundled plugin is left out of this chat because one of its files "
                                 "cannot be read now (held open by another program?); the app re-pins it once the file is free.\n")
                return result
            raise ValueError("Vibe Work's bundled plugin is unavailable because another plugin shadows or collides with it. "
                             "Remove or rename the conflicting plugin, then reopen the chat.")
        return result

    _enablement.is_required_plugin = is_required
    PluginResolver.resolve = checked
