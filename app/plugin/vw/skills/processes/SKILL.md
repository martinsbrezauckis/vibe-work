---
name: processes
description: Vibe Work's process tools - processes_list, process_start, process_stop, process_restart and port_lease for servers, watchers and long-running commands, and busy ports.
---

Vibe Work runs chat processes through `mcp_vw` in `run_typescript`; one program has 60 s for all of its tool calls:

```ts
await tools.mcp_vw.processes_list({});
```

```ts
await tools.mcp_vw.process_start({ command: "python3 -m http.server $PORT --bind 127.0.0.1" }); // bash
// Windows PowerShell: "python -m http.server $PORT --bind 127.0.0.1"
```

Use the user's own Python for these examples, never the selected Vibe installation.

1. `processes_list` lists this chat's processes with their pids, ports and URLs, including servers started earlier that are still running ("started earlier, still running").
   The status bar's running-process count opens Processes. Left running lists agent processes that outlived their deleted chat, with pid, chat title and recorded command when known. Stop ends the process and its children.
2. `process_start` (`command`, optional chat `cwd` and `port`) starts a detached process that survives Vibe stopping and Quit Vibe Work. A Windows job that forbids breakaway may end processes on Quit; background shell commands and `tools.process.start` do not survive.
3. `PORT` is leased: `$PORT` in bash and Windows PowerShell (`$env:PORT` also works there). `port_lease` lists the leased ports. Windows runs `pwsh` 7 when it is installed (`&&` works), else 5.1 (no `&&`). The process record's `shell` says which ran. If the command listens on another port, the reply's `portNote` says so and `url` is where it answers.
4. `process_stop({ pid })` and `process_restart({ pid })` take a pid from `processes_list`. The list keeps the last 1 KiB of captured output for eight recent finished processes in this chat (64 across the app), including after stop; older entries are evicted, and closing the app clears finished snapshots. Both refuse processes of other chats or apps. A shell `kill` of another chat's or app's process, or of a computed target, asks the user; a literal kill of this chat's own process passes. `kill -0 <pid>` only checks that the pid exists and runs without asking.
5. A start or restart can answer pending or unknown; `processes_list` then shows whether it runs. `preview_open` shows a listening server in the Browser tab (`vw:preview`).
6. Shell commands have a length limit; the file tools write long scripts, HTML and CSS without one.
7. On Windows the `bash` tool is Git Bash (PowerShell when Git is not installed). In Git Bash write `cmd //c dir`, not `cmd /c dir` (`/c` turns into `C:/`); `taskkill /F /PID 123` works as written. `process_start` runs PowerShell, where `/c` is fine.
