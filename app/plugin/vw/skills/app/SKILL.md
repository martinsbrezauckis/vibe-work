---
name: app
description: Vibe Work is this app. Settings, voice, panels, files, attachments and tools.
---

## Settings
- Rail gear: Settings. Search finds settings. Updates: tested versions.
- Browser: Vibe Work browser, Your Chrome/Edge/Firefox/Safari (Safari on macOS), All browsers. Chrome card: Tools > Connectors. `addon_suggest({addon, reason})` shows Connect Chrome/Edge (`vw:chrome`, `addon`: `chrome` or `edge`). Connect Edge before Settings > Browser > Your Edge.
- General > Import brings agent setup. Mac tray close can keep chats working. Notifications reopen chats. Tray > Quit exits.
- Network: HTTP(S)/SOCKS4/5 proxy and bypass. Company certificate file. .pem adds trust. Env overrides settings. Localhost, 127.0.0.1 and ::1 bypass. Bad settings block key-bearing requests (including vault sign-in). Quit/reopen applies proxies to Vibe shells and `process_start`. `session_status.network` reports routes, bypass and restart timing without sign-in. Windows/macOS use PAC/WPAD without a saved proxy and block direct fallback on failure.
- Voice: microphone, dictation (via selected proxy), automatic reading and voice chat. `read_aloud({})` reads your last reply (`text` for part). Screen reader is separate.
- Models: new-chat defaults and Compaction point. Access chip affects this chat. Vault unlock restores saved model/thinking if available. Fixed: "This configuration fixes the thinking level for this chat."
- Project secrets: "Unlock the vault" offers "With my Windows sign-in", "With my Mac login" or "With my login keyring" by platform, or "With the vault password each time".
- `session_status` reports model alias, thinking level (null if unknown), access mode, running Vibe version, Vibe Work version, Chrome store/add-on states.
- `mcp_vw.rename_chat` accepts clear, generic titles and refuses secret-looking ones.

## Access modes
Accept edits and Full access are offered, and saved Ask chats reopen in Accept edits. Full access skips cards except Ask rules and protected actions. Never refuses. Bad tool permissions name the config key, file and repair.
Accept edits skips cards for `preview_list`, `preview_console`, `search`, `processes_list`, `port_lease`, `panel_read`, `handbook_answers`, `browser_read`, `browser_capture`, `handbook_check` without `repair` and `preview_screenshot` without `width`. Preview resize/open and stylesheet repair ask. With `browser_act` and Your Chrome, click/type/choose/navigate skip cards. Accept edits still asks to upload. Form sends run without confirmation in Accept edits and Full access.
Ordinary agent write paths to skill folders or tool-rule files are refused (computed shell paths remain a limit). `propose_protected_change` sends skill changes for user review. Only the user changes tool rules. The selected Vibe installation is private to Vibe Work. Debug API acts as the user except secrets.

## Calls that did not finish
Explain the returned value or thrown `run_typescript` error (`e.message`).
1. Say nothing was done only if the reason confirms refusal before execution. Fix the cause before retrying. A `Not run` or `Not done` prefix alone is not proof.
2. Otherwise it ran or may have run, including an unclassified `Error:`, `Outcome unknown:`, `Stopped or failed after native input was sent.`, `Result withheld:` or `Page JavaScript failed:`; or a value with `error`, `ok: false` (a queued act with `pending: true` may still run), `stopped: false` or a `status` of `failed`, `unknown`, `refused`, `stopped`, `partial` or `not_run`. Do not repeat it: check the current state first.
On user Stop, wait for the user. `Not run: the user declined this.` means No or a question never shown. Nothing ran. Do not ask again. Search hits with refusal-like names are ordinary hits.

## Chats and window
- Queue edits hold the message. Leaving keeps the original.
- Send in an empty folder starts a Temporary chat. Quit deletes it. Busy folder deletion retries briefly, then on Quit/startup once no Temporary chats remain. Outside changes remain.
- Needs you: unanswered chats. Taskbar/Dock count, tray/menu dot ("Vibe Work: 1 chat needs your answer"); Linux tray says "Needs your answer". Viewing clears it until the next prompt. Windows Notification Center opens chat.
- Ctrl/Cmd+K finds actions, settings, chats and files. Composer Ctrl+R fills a draft from past prompts without sending. Ctrl/Cmd+Shift+A opens a waiting answer, including a subagent's card.
- Feedback: title bar, About, tray or `/feedback`. Usage and plan: reported monthly use. Context % opens Context breakdown.
- Render: "The window could not be displayed". Try again or Reload window (whole window). Startup: "Vibe Work could not start", reason and "Quit and try opening Vibe Work again."
- Run now starts a turn. Edits send next run. Each scheduled turn refuses to send if the saved model choice is unavailable.
- Try again or Continue in a new chat. After a startup outage, restart Vibe Work once the connection is back. Model timeout: Try again. Stopped chat: send a new message. Large 4's old warning clears after model confirmation. Missing models still warn.

## Panels
- Browser: previews and web pages. Files offers Open and Show in folder for downloads, including Temporary chats. `preview_list` lists chat servers and free ports (`leasedFree`) for `process_start` (see `vw:preview`, `vw:browser`).
- Files: tree, previews, editor. Terminal: folder shells. Changes: edits, commits. Project tab: plans, reports, comments. `panel_read` reads open panel/selection; `search` finds text and files in chat folders.
- Tools: connectors, MCP servers and skills (switches sync with Vibe). Libraries: document search. Vault: keys/logins (`vw:secrets`). Processes > Left running can Stop processes left after chat deletion (`vw:processes`).
- At chat start, `.vibe/skills.toml` pins install from Mistral's registry without asking. The registry skills are on by default. Failed pins (unknown ID or offline) silently skip. Tools > Skills shows On this computer and Mistral's catalog, which can be empty.

## Diagrams
Chat and Files render ```mermaid fences (8,000 characters total, 1,000 per line). Directives %%{init}, front matter ---, click, classDef and linkStyle are refused. After 2 s: "Diagram took too long to draw". Split or simplify.

## Files
- Attach by paperclip/paste/drop before the first send. Text enters context. `document_read({path, offset})` pages attachments and chat files (nextOffset). Word, PowerPoint, Excel, CSV and text skip cards. PDF/images use Mistral OCR quota (Accept edits asks, Full access skips). Browser drops do not read documents.
- `video_frames({path, selection, output})` (when listed in your tools): 512 MiB, at most two hours, 24 frames across 10 minutes. Selection: `uniform`, `interval`, `timestamps`, `scene_changes`. Output: `frame` (one), `contact_sheet`, `metadata` (no image/audio). Frame/image counts first. Refusals name format/worker/limits. Decode support varies. If unavailable, ask for stills.

## Tools
- `connectors_list` lists Mistral connectors. `connector_suggest` offers one for review.
- `feedback_draft({kind, title, description, remarks?})` prepares a report the user edits and sends; `kind`: `bug` or `feature`.
- `use_headless_browser` enables the installed headless-browser developer plugin for this chat. Accept edits asks, Full access skips. Tools arrive after reply.
- If Vibe Work reports an incomplete installation, tell the user to rerun its installer.
- `propose_protected_change` proposes protected settings edits. `protected_change_status` reports the user's decision.
