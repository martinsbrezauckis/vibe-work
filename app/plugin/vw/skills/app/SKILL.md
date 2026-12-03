---
name: app
description: Vibe Work is this app. Settings, voice, panels, files, attachments and tools.
---

## Settings
- Rail gear: General; Appearance; Accessibility; Account; Project secrets; Usage and plan; Models and agent; Browser; Safety; Allowed without asking; Instructions; Knowledge base; Voice; Notifications; Privacy and data; Network; Updates; Developer; About.
- Browser: Vibe Work browser, Your Chrome, Your Edge, Your Firefox, Your Safari (macOS), All browsers. Tools > Connectors: Chrome card. `addon_suggest({addon, reason})` shows Connect Chrome/Edge cards (`vw:chrome`); `addon` is `chrome` or `edge`. Edge opens Settings > Browser > Your Edge (Connect Edge first).
- General: Import brings agent setup. Mac tray close keeps chats working if available. Notifications reopen chats; tray > Quit ends app.
- Search finds settings; updates: tested versions.
- Network: HTTPS/HTTP/other proxy and bypass fields; Company certificate file. .pem adds trust. HTTP(S)/SOCKS4/5 and vault sign-in work. Localhost, 127.0.0.1 and ::1 bypass. Env overrides settings. Bad settings stop key-bearing requests; repair in Settings > Network. Quit/reopen applies proxies to Vibe shell commands; tray close does not. `process_start` keeps startup env. `session_status.network` reports routes/exclusions/restart timing, no sign-in. Windows/macOS use PAC/WPAD without a saved proxy; failed lookup never goes direct.
- Voice: microphone, dictation, read aloud, automatic reading and voice chat. Dictation uses selected proxy. `read_aloud({})` reads your last reply (`text` for part). Screen reader separate.
- Models: new-chat defaults; Compaction point. Access chip: this chat only. Saved model/thinking restore after vault unlock if available. Fixed: "This configuration fixes the thinking level for this chat."
- Project secrets: "Unlock the vault" offers "With my Windows sign-in", "With my Mac login" or "With my login keyring" by platform, or "With the vault password each time".
- `session_status` reports model alias, thinking level (null if unknown), access mode, running Vibe version, Vibe Work version, Chrome store/add-on states.
- Use `mcp_vw.rename_chat` for clear, generic chat titles; secret-looking titles refused.

## Access modes
Accept edits and Full access are offered; saved Ask chats reopen in Accept edits. Full access skips cards except your Ask rules and protected actions; Never refuses. Bad tool permissions in Vibe Work's config name the key, file and repair.
Accept edits skips cards for `preview_list`, `preview_console`, `search`, `processes_list`, `port_lease`, `panel_read`, `handbook_answers`, `browser_read`, `browser_capture`, `handbook_check` without `repair` and `preview_screenshot` without `width`. Preview resize/open and stylesheet repair ask. `browser_act` and Your Chrome: click, type, choose, navigate without cards; Accept edits keeps upload cards. Form sends run without confirmation in Accept edits and Full access.
Ordinary agent write paths to skill folders or tool-rule files are refused; computed shell paths remain a limit. `propose_protected_change` sends skill changes for the user's review; only the user changes tool rules. The selected Vibe installation is private to Vibe Work. The Debug API controls app actions as the user, except secrets.

## Calls that did not finish
A call comes back as a thrown error in `run_typescript` (`e.message` is the reason) or as a value. Read its text and fields, and tell the user why:
1. A reason may say the call was refused before it ran. Only then is it safe to say nothing was done; solve the reason before trying again. A `Not run` or `Not done` prefix alone is not proof.
2. Otherwise it ran or may have run, including an unclassified `Error:`, `Outcome unknown:`, `Stopped or failed after native input was sent.`, `Result withheld:` or `Page JavaScript failed:`; or a value with `error`, `ok: false` (a queued act with `pending: true` may still run), `stopped: false` or a `status` of `failed`, `unknown`, `refused`, `stopped`, `partial` or `not_run`. Do not repeat it: check the current state first.
A Stop from the user ends the work: do not go on; wait for the user. The value `Not run: the user declined this.` is a No from the user, or a question that could not be shown to them; nothing was done either way, so do not ask again. A search hit whose file name looks like a refusal is a hit, not a refusal.

## Chats and window
- Queue edits hold the message; leaving cancels the edit and keeps the original.
- Send in an empty folder starts a Temporary chat. Quit deletes it; startup retries failures. Busy folder removal retries briefly, then on Quit/startup once no Temporary chats remain. Outside changes remain.
- Needs you: unanswered chats. Taskbar/Dock count, tray/menu dot ("Vibe Work: 1 chat needs your answer"); Linux tray says "Needs your answer". Viewing clears it until the next prompt. Windows Notification Center opens chat.
- Ctrl/Cmd+K finds actions, settings, chats and files. Ctrl+R searches past prompts in the composer; choosing one fills the draft without sending. Ctrl/Cmd+Shift+A opens a waiting answer, including a subagent's card.
- Feedback: title bar, About, tray or `/feedback`. Usage and plan shows monthly use when reported; Context % opens Context breakdown.
- Render error: "The window could not be displayed" with Try again and Reload window (whole window). Startup error: "Vibe Work could not start", its reason and "Quit and try opening Vibe Work again."

- Run now starts a turn; edits send next run. Each scheduled turn checks the saved model choice; if unavailable, it refuses to send.
- A stuck chat offers Try again or Continue in a new chat. If the provider was unreachable at startup, restart Vibe Work once the connection is back. Model timeout: Try again. Stopped chat: send a new message. Large 4's old warning clears after model confirmation; a missing model still warns.

## Panels
- Browser: App preview/web pages. Files offers Open and Show in folder for downloads, including Temporary chats. `preview_list` lists chat servers and free leased ports (`leasedFree`) for `process_start`; see `vw:preview` and `vw:browser`.
- Files: tree, previews, editor. Terminal: folder shells. Changes: edits, commits. Project tab: plans, reports, comments. `panel_read` reads open panel/selection; `search` finds text and files in chat folders.
- Tools: connectors, MCP servers, skills; switches sync with Vibe. Libraries: document search. Vault: keys and logins (`vw:secrets`). Processes > Left running lists agent processes surviving chat deletion, with Stop (`vw:processes`).
- Folder pins in `.vibe/skills.toml` install from Mistral's skill registry on chat start, without asking; registry skills are on by default. Unfetchable pins (unknown id, no connection) silently skip; chat starts without them. Tools > Skills lists On this computer and Mistral's catalog, possibly empty.

## Diagrams
Chat and Files render Markdown ```mermaid fences for flowcharts, timelines, charts and structure. Config/style directives (%%{init}, front matter ---, click, style, classDef, linkStyle) and oversized diagrams (8,000 characters total, 1,000 per line) are refused. After 2 s: "Diagram took too long to draw"; simplify or split.

## Files
- Paperclip, paste or drop attaches before the first message. Text enters context; `document_read({path, offset})` reads attachments or chat files in place (nextOffset pages): Word, PowerPoint, Excel, CSV and text need no card. PDF/images use Mistral OCR quota; Accept edits asks, Full access skips. Browser drops do not read documents.
- `video_frames({path, selection, output})` (when listed in your tools) reads video up to 512 MiB and at most two hours. Selection: `uniform`, `interval`, `timestamps` or `scene_changes`; output: `frame`, `contact_sheet` or `metadata`. Limit: 24 frames across 10 minutes; `frame` requires one. Metadata sends no image or audio. Frame/image counts first; refusals name format/worker/limits. Decode support varies. If unavailable, ask for stills.

## Other tools
- `connectors_list` lists Mistral connectors; `connector_suggest` offers one for review.
- `feedback_draft({kind, title, description, remarks?})` prepares a report the user edits and sends; `kind`: `bug` or `feature`.
- `use_headless_browser` enables the chat's installed headless-browser developer plugin; Accept edits asks before start, Full access skips the card. Tools arrive after this reply.
- If a result says Vibe Work is not installed completely, tell the user; running its installer again repairs it.
- `propose_protected_change` proposes protected agent settings changes; `protected_change_status` reports the user's decision.
