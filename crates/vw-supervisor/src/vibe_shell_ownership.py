"""Own each admitted local shell launch until its native exit is known.

Included by the pinned launcher. The runtime binds actions to an exact turn.
A private control socket owns POSIX cleanup, and a Job Object owns Windows
cleanup. An interrupted turn and an ended process are independent outcomes.
"""

_SHELL_STOP_GRACE = 0.25
_SHELL_STOP_LIMIT = 2.0
_SHELL_STOP_UNCONFIRMED = "shell_stop_unconfirmed"
# The native child outcome is already delivered to its parent agent. Keep this
# copy aligned with the application vocabulary. The outcome never starts a new turn itself.
_AGENT_COMMAND_STOPPED = "The user stopped the command."
_AGENT_COMMAND_GROUP_STOPPED = "The user stopped the command. Processes it started in the background may still be running."
_AGENT_COMMAND_UNCONFIRMED = "The user stopped this turn. Vibe Work could not confirm that the command ended."

# The command starts behind a pipe so the launcher can record its native
# identity before it can fork or write. The command never inherits the control
# connection. The worker remains the sole parent of the gated process.
_SHELL_GATE = """
import os, sys
gate = int(sys.argv[1])
start = os.read(gate, 1)
os.close(gate)
if start != b"G":
    sys.exit(125)
os.execvpe(sys.argv[2], sys.argv[2:], os.environ)
"""

_POSIX_SHELL_WORKER = r"""
import ctypes, json, os, select, signal, socket, subprocess, sys, time

GRACE = float(sys.argv[2])
LIMIT = float(sys.argv[3])
LINUX = sys.platform == "linux"
HERE = os.getpid()


def identity(pid):
    try:
        with open(f"/proc/{pid}/stat", "rb") as source:
            fields = source.read().rsplit(b")", 1)[1].split()
        return int(fields[1]), int(fields[19])
    except (OSError, ValueError, IndexError):
        return None


def native_children(pid):
    try:
        tasks = os.scandir(f"/proc/{pid}/task")
    except FileNotFoundError:
        return
    with tasks:
        for thread in tasks:
            try:
                with open(f"{thread.path}/children", "rb") as source:
                    yield from map(int, source.read().split())
            except FileNotFoundError:
                # A concurrent thread exit can move a child to another
                # ancestry edge. The next pass and the reaper see it there.
                continue


def signal_linux_tree(number, already_signalled):
    # Discover only this subreaper's descendants. Recheck every parent edge,
    # including the start token, after opening the candidate's PID fd. A
    # candidate that reparented midway is considered again on the next pass.
    owner = identity(HERE)
    if owner is None:
        return
    pending = [(pid, ((HERE, owner),)) for pid in set(native_children(HERE))]
    visited = {HERE}
    while pending:
        pid, ancestry = pending.pop()
        if pid in visited or (facts := identity(pid)) is None or facts[0] != ancestry[-1][0]:
            continue
        visited.add(pid)
        lineage = ancestry + ((pid, facts),)
        pending.extend((child, lineage) for child in set(native_children(pid)))
        if (pid, facts[1]) in already_signalled:
            continue
        try:
            descriptor = os.pidfd_open(pid)
        except (OSError, ValueError):
            continue
        try:
            if all(identity(member) == expected for member, expected in reversed(lineage)):
                signal.pidfd_send_signal(descriptor, number)
                already_signalled.add((pid, facts[1]))
        except (ProcessLookupError, PermissionError):
            # A vanished member is reaped below. A member this user can no
            # longer signal keeps the scope unconfirmed until it actually exits.
            pass
        finally:
            os.close(descriptor)


def reap_linux(root, code):
    while True:
        try:
            pid, status = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return code, True
        if not pid:
            return code, False
        if pid == root:
            code = os.waitstatus_to_exitcode(status)


def mac_shell_exited(pid):
    # WNOWAIT keeps the shell PID pinned to this group even if it is already a
    # zombie. Darwin can also report a stopped child on a WEXITED-only wait.
    result = os.waitid(os.P_PID, pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
    if result is not None and result.si_code == os.CLD_STOPPED:
        # Consume this notification without reaping a terminal shell status.
        os.waitid(os.P_PID, pid, os.WSTOPPED | os.WNOHANG)
        return False
    return result is not None and result.si_code in (os.CLD_EXITED, os.CLD_KILLED, os.CLD_DUMPED)


def mac_group_live(group):
    result = subprocess.run(
        ["/bin/ps", "-axo", "pgid=,state="],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True, timeout=.2,
    )
    groups = [row.split() for row in result.stdout.splitlines()]
    if not any(int(pgid) == HERE for pgid, _ in groups):
        raise OSError("The private shell session was not visible")
    return any(int(pgid) == group and not state.startswith(b"Z") for pgid, state in groups)


def send(connection, payload):
    try:
        connection.sendall(json.dumps(payload).encode("ascii") + b"\n")
    except OSError:
        # Loss of the caller never authorizes keeping a running command.
        pass


def run(connection):
    if LINUX:
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER
            raise OSError(ctypes.get_errno(), "Could not retain shell descendants")
        if not hasattr(os, "pidfd_open") or not hasattr(signal, "pidfd_send_signal"):
            raise OSError("Native process handles are unavailable")
        probe = os.pidfd_open(HERE)
        try:
            signal.pidfd_send_signal(probe, 0)
        finally:
            os.close(probe)
    elif not hasattr(os, "waitid"):
        raise OSError("Cannot retain the shell process identity")

    gate_read, gate_write = os.pipe()
    empty_read, empty_write = os.pipe()
    os.close(empty_write)
    try:
        proc = subprocess.Popen(
            [sys.executable, "-I", "-S", "-c", sys.argv[4], str(gate_read), *sys.argv[5:]],
            stdin=empty_read, pass_fds=(gate_read,), process_group=0,
        )
    except BaseException:
        os.close(gate_write)
        raise
    finally:
        os.close(gate_read)
        os.close(empty_read)

    pid = proc.pid
    started = False
    try:
        send(connection, {"pid": pid})
        # The launcher must prove the identity and open the gate. Socket loss
        # and a Stop before that point both leave the command unstarted.
        if select.select([connection], [], [], LIMIT)[0] and connection.recv(1) == b"G":
            os.write(gate_write, b"G")
            started = True
    finally:
        os.close(gate_write)

    began = None if started else time.monotonic()
    code = None
    forced = False
    sent = set()
    signalled_group = None
    while True:
        if LINUX:
            code, empty = reap_linux(pid, code)
            if empty:
                proc.returncode = code
                send(connection, {"ended": "tree", "code": code, "forced": forced})
                return
            shell_exited = code is not None
        else:
            shell_exited = mac_shell_exited(pid)
            if shell_exited:
                try:
                    group_live = mac_group_live(pid)
                except (OSError, ValueError, subprocess.SubprocessError):
                    group_live = True
                if not group_live:
                    _, status = os.waitpid(pid, 0)
                    proc.returncode = os.waitstatus_to_exitcode(status)
                    send(connection, {"ended": "group", "code": proc.returncode, "forced": forced})
                    return

        if began is None and (shell_exited or select.select([connection], [], [], .01)[0]):
            began = time.monotonic()
        if began is None:
            continue

        elapsed = time.monotonic() - began
        if elapsed >= LIMIT:
            send(connection, {"ended": "unknown", "code": code, "forced": forced})
            return
        number = signal.SIGTERM if elapsed < GRACE else signal.SIGKILL
        if number == signal.SIGKILL and not forced:
            forced = True
            sent.clear()
        if LINUX:
            try:
                signal_linux_tree(number, sent)
            except OSError:
                # A transient observation failure cannot prove exit. Continue
                # until the kernel reports no children or the receipt expires.
                pass
        elif number != signalled_group:
            # The unreaped direct child pins the private group number. A
            # descendant in a different group has no such proof here.
            try:
                os.killpg(pid, number)
            except ProcessLookupError:
                pass
            signalled_group = number
        time.sleep(.01)


with socket.socket(fileno=int(sys.argv[1])) as control:
    try:
        run(control)
    except (OSError, ValueError, subprocess.SubprocessError):
        send(control, {"ended": "unknown", "code": None, "forced": False})
"""


def install_shell_ownership_guard(adapter):
    """Make native command outcome available to the exact-turn Stop handlers."""
    import asyncio
    import contextvars
    import json
    import os
    import socket
    import sys
    import subprocess
    from contextlib import suppress
    from dataclasses import replace
    from functools import wraps
    from pydantic import Field
    from mistralai_vibe_local_harness.vibe import _sandbox_helper, _shell_tools
    from mistralai_vibe_local_harness.vibe._runtime import DurableSessionRuntime
    from mistralai_vibe_local_harness.vibe._session import UnifiedHarnessSessionBackend

    current = contextvars.ContextVar("vw_shell_action", default=None)
    person_stop = contextvars.ContextVar("vw_person_shell_stop", default=False)
    resolve_action = DurableSessionRuntime._resolve_action
    spawn_shell = _sandbox_helper.spawn_shell
    kill_shell = _sandbox_helper.kill
    run_bash = _shell_tools.run_bash
    interrupt_runtime = DurableSessionRuntime.interrupt
    interrupt_core = UnifiedHarnessSessionBackend._interrupt_core_turn
    interrupt_child = UnifiedHarnessSessionBackend._interrupt_parent_turn

    class UnixShell:
        def __init__(self, process, reader, control, identity):
            self.process = process
            self.control = control
            self.identity = identity
            self.stdout = process.stdout
            self.stderr = process.stderr
            self.result = asyncio.create_task(self.read_outcome(reader))

        @property
        def pid(self):
            return self.identity[0]

        @property
        def returncode(self):
            return self.result.result()[1] if self.result.done() else None

        async def read_outcome(self, reader):
            try:
                payload = json.loads(await reader.readline())
                code = payload["code"]
                if payload["ended"] in ("tree", "group") and type(code) is int:
                    return payload["ended"], code
            except (OSError, ValueError, KeyError, TypeError):
                pass
            finally:
                self.control.close()
            return "unknown", None

        async def wait(self):
            _, code = await asyncio.shield(self.result)
            return code if code is not None else -1

        async def stop(self):
            if not self.result.done() and not self.control.is_closing():
                try:
                    self.control.write(b"S")
                except (OSError, RuntimeError):
                    self.control.close()
            ended, _ = await asyncio.shield(self.result)
            return ended if ended in ("tree", "group") else None

    class WindowsShell:
        def __init__(self, process, job, identity):
            from vibe.core.utils._windows_job_process import WindowsJobProcess

            self.process = process
            self.job_process = WindowsJobProcess(process, job)
            self.identity = identity
            self.stdout = process.stdout
            self.stderr = process.stderr

        @property
        def pid(self):
            return self.identity[0]

        @property
        def returncode(self):
            return self.process.returncode

        async def wait(self):
            return await self.process.wait()

        async def stop(self):
            # This route starts without a console. Terminating its private Job
            # is the bounded path. A leader exit alone is insufficient.
            try:
                ended = await self.job_process.terminate(timeout_seconds=_SHELL_STOP_LIMIT)
                return "tree" if ended else None
            finally:
                self.job_process.close()

    class Turn:
        def __init__(self):
            self.launches = []
            self.stopping = None
            self.deadline = None
            self.interrupted_command = False
            self.publish_outcome = False
            self.unowned = False

        def start_stop(self, *, by_person=False):
            self.publish_outcome |= by_person
            if self.stopping is None:
                self.interrupted_command = any(launch.running() for launch in self.launches)
                self.deadline = asyncio.get_running_loop().time() + _SHELL_STOP_LIMIT
                self.stopping = asyncio.create_task(self.stop())
            return self.stopping

        async def stop(self):
            if not self.launches:
                return "tree" if not self.unowned else None
            try:
                async with asyncio.timeout_at(self.deadline):
                    results = await asyncio.gather(*(launch.stop() for launch in self.launches))
                    if self.unowned or None in results:
                        return None
                    return "group" if "group" in results else "tree"
            except (OSError, TimeoutError):
                return None

    class Launch:
        def __init__(self, turn, argv, cwd, env):
            self.turn = turn
            self.started = False
            self.cancelled = False
            self.cleanup = None
            self.process = asyncio.create_task(
                self.spawn_windows(argv, cwd, env) if sys.platform == "win32"
                else self.spawn_unix(argv, cwd, env)
            )

        async def spawn_unix(self, argv, cwd, env):
            local, child = socket.socketpair()
            writer = None
            try:
                try:
                    process = await asyncio.create_subprocess_exec(
                        sys.executable, "-I", "-S", "-c", _POSIX_SHELL_WORKER,
                        str(child.fileno()), str(_SHELL_STOP_GRACE), str(_SHELL_STOP_LIMIT),
                        _SHELL_GATE, *_sandbox_helper.with_raised_oom_score(argv),
                        cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE, start_new_session=True, pass_fds=(child.fileno(),),
                    )
                finally:
                    child.close()
                reader, writer = await asyncio.open_connection(sock=local)
                async with asyncio.timeout(_SHELL_STOP_LIMIT):
                    ready = json.loads(await reader.readline())
                pid = ready["pid"]
                if type(pid) is not int or os.getpgid(pid) != pid or os.getsid(pid) != process.pid:
                    raise OSError("Shell process ownership is unavailable")
                identity = (pid, native_process_start_token(pid))  # noqa: F821
                owned = UnixShell(process, reader, writer, identity)
                if not self.cancelled and self.turn.stopping is None:
                    self.started = True
                    writer.write(b"G")
                return owned
            except (KeyError, ValueError, TypeError, TimeoutError) as error:
                raise OSError("Shell process ownership is unavailable") from error
            finally:
                if writer is None:
                    local.close()
                elif not self.started:
                    writer.close()

        async def spawn_windows(self, argv, cwd, env):
            from vibe.core.utils._windows_job import (
                CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
                create_windows_job, resume_primary_thread,
            )

            job = create_windows_job()
            proc = None
            try:
                proc = await asyncio.create_subprocess_exec(
                    *argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                    creationflags=CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | CREATE_SUSPENDED,
                )
                job.assign(proc.pid)
                identity = (proc.pid, native_process_start_token(proc.pid))  # noqa: F821
                owned = WindowsShell(proc, job, identity)
                if not self.cancelled and self.turn.stopping is None:
                    resume_primary_thread(proc.pid)
                    self.started = True
                return owned
            except BaseException:
                if proc is not None:
                    with suppress(OSError):
                        proc.kill()  # Still our suspended direct child.
                job.close()
                raise

        def running(self):
            if not self.started:
                return False
            if not self.process.done():
                return True
            return self.cleanup is None or not self.cleanup.done()

        async def stop(self):
            self.cancelled = True
            if self.cleanup is None:
                self.cleanup = asyncio.create_task(self.finish())
            return await asyncio.shield(self.cleanup)

        async def finish(self):
            try:
                async with asyncio.timeout(_SHELL_STOP_LIMIT):
                    process = await asyncio.shield(self.process)
                    scope = await process.stop()
            except (OSError, TimeoutError):
                scope = None
            return scope if self.started else "tree"

    def turn_for(runtime, turn_id, create=False):
        turns = getattr(runtime, "_vw_shell_turns", None)
        if turns is None:
            if not create:
                return None
            turns = runtime._vw_shell_turns = {}
        if create and turn_id not in turns:
            # A later turn cannot inherit an unresolved earlier launch. Retain
            # an unknown outcome independently for exact retries of that Stop.
            for old_id, turn in list(turns.items()):
                if old_id != turn_id and not turn.unowned and all(
                    launch.cleanup is not None and launch.cleanup.done()
                    and not launch.cleanup.cancelled() and launch.cleanup.exception() is None
                    and launch.cleanup.result()
                    for launch in turn.launches
                ):
                    del turns[old_id]
            turns[turn_id] = Turn()
        return turns.get(turn_id)

    @wraps(resolve_action)
    async def resolve(self, action, **kwargs):
        if getattr(getattr(action, "call", None), "name", None) != "file_system.bash":
            return await resolve_action(self, action, **kwargs)
        turn = turn_for(self, action.turn_id, create=True)
        token = current.set(turn)
        try:
            return await resolve_action(self, action, **kwargs)
        finally:
            current.reset(token)

    @wraps(run_bash)
    async def bash(args, config, **kwargs):
        turn = current.get()
        if turn is not None and config.sandbox is not None:
            if turn.stopping is not None:
                raise OSError("This command was stopped before launch")
            turn.unowned = True
        return await run_bash(args, config, **kwargs)

    @wraps(spawn_shell)
    async def spawn(argv, *, cwd, env):
        # The process started below gets exactly this environment, so the service tokens go here, for every shell.
        env = without_service_tokens(env)  # noqa: F821 - launch.rs prepends vibe_command_env_guard.py
        turn = current.get()
        if turn is None:
            return await spawn_shell(argv, cwd=cwd, env=env)
        if turn.stopping is not None:
            raise OSError("This command was stopped before launch")
        launch = Launch(turn, argv, cwd, env)
        turn.launches.append(launch)
        try:
            process = await asyncio.shield(launch.process)
        except asyncio.CancelledError:
            await asyncio.shield(launch.stop())
            raise
        process.vw_launch = launch
        return process

    @wraps(kill_shell)
    async def kill(process):
        if isinstance(process, (UnixShell, WindowsShell)):
            await process.vw_launch.stop()
        else:
            await kill_shell(process)

    @wraps(interrupt_core)
    async def stop_root(self, runtime, expected_turn_id, **kwargs):
        turn = turn_for(runtime, expected_turn_id, create=runtime.inspection.active_turn_id == expected_turn_id)
        if turn is not None and runtime.inspection.active_turn_id == expected_turn_id:
            turn.start_stop(by_person=person_stop.get())
        return await interrupt_core(self, runtime, expected_turn_id, **kwargs)

    @wraps(interrupt_child)
    async def stop_child(self, *, target, **kwargs):
        runtime = self._runtime_for_host()
        turn_id = target.command.turn_id
        turn = turn_for(runtime, turn_id, create=runtime.inspection.active_turn_id == turn_id)
        if turn is not None and runtime.inspection.active_turn_id == turn_id:
            turn.start_stop(by_person=person_stop.get())
        return await interrupt_child(self, target=target, **kwargs)

    @wraps(interrupt_runtime)
    async def record_interrupt(self, *, expected_turn_id, reason=None):
        turn = turn_for(self, expected_turn_id)
        if turn is not None and turn.publish_outcome and (turn.interrupted_command or turn.unowned):
            scope = await asyncio.shield(turn.start_stop())
            if scope == "group":
                reason = _AGENT_COMMAND_GROUP_STOPPED
            else:
                reason = _AGENT_COMMAND_STOPPED if scope else _AGENT_COMMAND_UNCONFIRMED
        return await interrupt_runtime(self, expected_turn_id=expected_turn_id, reason=reason)

    def owned_turn(session, turn_id):
        if session is None or session._runtime is None or not turn_id:
            return None
        return turn_for(session._runtime, turn_id)

    def shell_session(backend, session_id):
        if session_id == backend.session_id:
            return backend._session
        if backend._host is not None and backend.references_child(session_id):
            return backend._host._live_session(session_id)
        return None

    def start_active(backend, session, session_id, turn_id, *, by_person):
        if session is None or not turn_id or session.active_turn_id != turn_id:
            return owned_turn(session, turn_id)
        if session_id != backend.session_id:
            controller = backend._host._subagent_controller(backend.session_id)
            records = controller._subagents().children if controller is not None else {}
            if not any(
                child.child_session_id == session_id
                and getattr(getattr(child.state, "active", None), "turn_id", None) == turn_id
                for child in records.values()
            ):
                return owned_turn(session, turn_id)
        runtime = session._runtime
        if runtime is None or runtime.inspection.active_turn_id != turn_id:
            return owned_turn(session, turn_id)
        turn = turn_for(runtime, turn_id, create=True)
        turn.start_stop(by_person=by_person)
        return turn

    class InterruptReceipt(adapter.TurnInterruptResponse):
        vw_command_stopped: bool = Field(default=True, alias="vwCommandStopped")
        vw_command_descendants_unknown: bool | None = Field(
            default=None, alias="vwCommandDescendantsUnknown", exclude_if=lambda value: value is None,
        )

    class FamilyReceipt(adapter.SessionSubagentsInterruptResponse):
        vw_command_stopped: bool = Field(default=True, alias="vwCommandStopped")
        vw_command_descendants_unknown: bool | None = Field(
            default=None, alias="vwCommandDescendantsUnknown", exclude_if=lambda value: value is None,
        )

    class ApprovalReceipt(adapter.CallbackResultResponse):
        vw_command_stopped: bool = Field(default=True, alias="vwCommandStopped")
        vw_command_descendants_unknown: bool | None = Field(
            default=None, alias="vwCommandDescendantsUnknown", exclude_if=lambda value: value is None,
        )

    def receipt(receipt_type, response, scope):
        values = response.model_dump()
        values["vwCommandStopped"] = scope is not None
        if scope == "group":
            values["vwCommandDescendantsUnknown"] = True
        return receipt_type.model_validate(values)

    def unconfirmed(result):
        data = {"harnessCode": _SHELL_STOP_UNCONFIRMED}
        if isinstance(result, adapter.SessionSubagentsInterruptResponse):
            data["results"] = [
                item.model_dump(mode="json", by_alias=True) for item in result.results
            ]
        return adapter.SessionBackendError(
            adapter.ProtocolErrorCode.CONFLICT, "The command's exit could not be confirmed.",
            data=data, expected=True,
            after_response=getattr(result, "after_response", None),
            on_response_abandoned=getattr(result, "on_response_abandoned", None),
        )

    backend = adapter.UnifiedHarnessBackendAdapter
    raw_interrupt = backend.interrupt_turn
    interrupt_family = backend._interrupt_subagents
    answer_callback = backend.respond_to_callback

    def abandon(task):
        # The existing native cancellation is still settling its exact turn.
        # Let it finish without claiming the caller received its response.
        if not task.cancelled() and task.exception() is None:
            callback = getattr(task.result(), "on_response_abandoned", None)
            if callback is not None:
                callback()

    async def native_interrupt(awaitable, turns):
        deadlines = [
            turn.deadline for turn in turns if turn is not None and turn.deadline is not None
            and (turn.interrupted_command or turn.unowned)
        ]
        if not deadlines:
            return await awaitable
        native = asyncio.create_task(awaitable)
        try:
            async with asyncio.timeout_at(min(deadlines)):
                return await asyncio.shield(native)
        except TimeoutError:
            native.add_done_callback(abandon)
            raise unconfirmed(None) from None
        except asyncio.CancelledError:
            native.add_done_callback(abandon)
            raise

    async def ended(turn, result):
        if turn is None:
            return None
        scope = await asyncio.shield(turn.start_stop())
        if scope is None:
            raise unconfirmed(result)
        return scope if turn.interrupted_command else None

    @wraps(raw_interrupt)
    async def interrupt(self, params):
        session = shell_session(self, params.session_id)
        turn = start_active(
            self, session, params.session_id, params.expected_turn_id, by_person=True,
        )
        token = person_stop.set(True)
        try:
            result = await native_interrupt(raw_interrupt(self, params), (turn,))
        finally:
            person_stop.reset(token)
        if result.response.accepted:
            turn = turn or owned_turn(session, params.expected_turn_id)
            if turn is not None:
                # Successful cleanup with no running shell is an explicit false receipt.
                # An unknown native outcome raises in ended() before a reply is written.
                scope = await ended(turn, result)
                return replace(result, response=receipt(InterruptReceipt, result.response, scope))
        return result

    @wraps(interrupt_family)
    async def family(self, reason):
        captured = {}
        by_person = reason == "Stopped by the user"
        if self._host is not None:
            for record in self._host.child_session_records(self.session_id):
                active = getattr(record.state, "active", None)
                if active is not None:
                    session = shell_session(self, record.child_session_id)
                    captured[record.child_session_id] = (
                        active.turn_id,
                        start_active(
                            self, session, record.child_session_id, active.turn_id,
                            by_person=by_person,
                        ),
                    )
        token = person_stop.set(by_person)
        try:
            response = await native_interrupt(
                interrupt_family(self, reason),
                [turn for _, turn in captured.values()],
            )
        finally:
            person_stop.reset(token)
        native_outcomes = {}
        for item in response.results:
            if (item.session_id in native_outcomes
                    or item.outcome not in ("interrupted", "notRunning")
                    or (item.outcome == "interrupted" and item.session_id not in captured)):
                raise unconfirmed(response)
            native_outcomes[item.session_id] = item.outcome
        still_active = {}
        if self._host is not None:
            still_active = {
                record.child_session_id: record.state.active
                for record in self._host.child_session_records(self.session_id)
                if getattr(record.state, "active", None) is not None
            }
        if not still_active.keys() <= captured.keys():
            raise unconfirmed(response)
        turns = []
        for child_id, (turn_id, turn) in captured.items():
            session = shell_session(self, child_id)
            turn = turn or owned_turn(session, turn_id)
            runtime = None if session is None else session._runtime
            active_turn = getattr(still_active.get(child_id), "turn_id", None)
            live_turns = {
                None if session is None else session.active_turn_id,
                None if runtime is None else runtime.inspection.active_turn_id,
            } - {None}
            session_active = turn_id in live_turns
            replaced = (active_turn is not None and active_turn != turn_id) or bool(live_turns - {turn_id})
            if replaced or (child_id not in native_outcomes and (child_id in still_active or session_active)):
                raise unconfirmed(response)
            if turn is None:
                if (session_active
                        or (native_outcomes.get(child_id) == "interrupted" and runtime is None)):
                    raise unconfirmed(response)
                continue
            turns.append(turn)
        # Each captured child must prove its owned scope empty. The boolean
        # records whether that scope had an active command, after validation.
        outcomes = await asyncio.gather(*(ended(turn, response) for turn in turns))
        if any(outcomes):
            scope = "group" if "group" in outcomes else "tree"
            return receipt(FamilyReceipt, response, scope)
        return response

    @wraps(answer_callback)
    async def answer(self, params):
        approval = self._approval_answer(params)
        if approval is None:
            return await answer_callback(self, params)
        callback, detail, output = approval
        decision = output.decision.type
        if decision != "cancel_turn" or decision not in detail.choices:
            return await answer_callback(self, params)
        session = shell_session(self, callback.session_id)
        turn = start_active(self, session, callback.session_id, callback.turn_id, by_person=True)
        token = person_stop.set(True)
        try:
            result = await native_interrupt(answer_callback(self, params), (turn,))
        finally:
            person_stop.reset(token)
        if result.response.accepted:
            scope = await ended(turn, result)
            if scope:
                return replace(result, response=receipt(ApprovalReceipt, result.response, scope))
        return result

    DurableSessionRuntime._resolve_action = resolve
    DurableSessionRuntime.interrupt = record_interrupt
    _shell_tools.run_bash = bash
    _sandbox_helper.spawn_shell = spawn
    _sandbox_helper.kill = kill
    UnifiedHarnessSessionBackend._interrupt_core_turn = stop_root
    UnifiedHarnessSessionBackend._interrupt_parent_turn = stop_child
    backend.interrupt_turn = interrupt
    backend._interrupt_subagents = family
    backend.respond_to_callback = answer
