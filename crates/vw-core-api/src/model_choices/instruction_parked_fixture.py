"""Install a settlement barrier in a disposable copy of the pinned runtime's environment."""

import asyncio
from functools import wraps
import os
from pathlib import Path
import shutil
import sys
import sysconfig
import venv


def hold_first_settlement(ready: Path) -> None:
    from mistralai_vibe_local_harness.vibe._runtime import DurableSessionRuntime
    from vibe.app_server._open_sessions import OpenSessions

    resume_took_session = asyncio.Event()
    held_session_id = None
    command = DurableSessionRuntime.command
    take_parked = OpenSessions.take_parked

    @wraps(command)
    async def command_with_settlement_barrier(self, **params):
        nonlocal held_session_id
        # The real command has published idle and released its locks. Its tracked turn
        # task still counts as work until this await finishes, even during channel close.
        result = await command(self, **params)
        if params["method"] == "turn/start" and held_session_id is None:
            held_session_id = self.session_id
            ready.touch()
            await resume_took_session.wait()
        return result

    @wraps(take_parked)
    def take_parked_and_release(self, session_id):
        parked = take_parked(self, session_id)
        # Resume now owns the parked chat. Release the task before any Stop waits for it.
        if parked is not None and session_id == held_session_id:
            resume_took_session.set()
        return parked

    DurableSessionRuntime.command = command_with_settlement_barrier
    OpenSessions.take_parked = take_parked_and_release


def prepare_environment(root: Path, server_name: str) -> None:
    selected_packages = Path(sysconfig.get_path("purelib"))
    venv.EnvBuilder().create(root)
    variables = {"base": str(root)}
    packages = Path(sysconfig.get_path("purelib", vars=variables))
    scripts = Path(sysconfig.get_path("scripts", vars=variables))
    if os.name == "nt":
        # The Windows interpreter resolver requires Vibe in the selected environment.
        shutil.copytree(
            selected_packages / "vibe",
            packages / "vibe",
            ignore=shutil.ignore_patterns("__pycache__"),
        )
    shutil.copyfile(__file__, packages / "vw_parked_fixture.py")
    # Use site processing so pinned wheels also load their own startup files,
    # including pywin32's interpreter setup on Windows.
    (packages / "vw_parked_fixture.pth").write_text(
        "import site, sys; sys.dont_write_bytecode = True; "
        f"site.addsitedir({str(selected_packages)!r}); import vw_parked_fixture\n",
        encoding="utf-8",
    )
    # The supervisor resolves this script to its sibling interpreter and then
    # supplies the ordinary guarded adapter argv itself.
    server = scripts / server_name
    server.write_text("#!python\n", encoding="utf-8")
    server.chmod(0o700)


if __name__ == "__main__":
    prepare_environment(Path(sys.argv[1]), sys.argv[2])
elif (ready_path := os.environ.get("VW_TEST_PARKED_TURN_READY")) and "--multiplex" in sys.argv:
    hold_first_settlement(Path(ready_path))
