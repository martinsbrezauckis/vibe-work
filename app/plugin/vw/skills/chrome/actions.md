# Your Chrome/Edge/Firefox/Safari: more actions

`chrome_execute {sessionId,action,args}` acts; `chrome_status {action}` gives schemas. Modes, ownership and Stop apply. Firefox: [firefox.md](firefox.md); Safari: [safari.md](safari.md).

After an argument refusal, check `chrome_status({ action, profileId })` and correct the call. `page.wait_for` needs `selector` and `state`; `page.wait` takes direct `text`, `ms`, `ref`, `url` or `load`, never `condition`. The Vibe Work browser uses flat `browser_act` arguments and `wait`.

E.g.: page `chrome_execute({ sessionId, action: "page.navigate", args: { url: "https://a.co/" } })`; read `chrome_execute({ sessionId, action: "page.read", args: {} })`; input `chrome_execute({ sessionId, action: "page.click", args: { ref } })`; element wait `chrome_execute({ sessionId, action: "page.wait_for", args: { selector: "#ready", state: "visible" } })`; delay `chrome_execute({ sessionId, action: "page.wait", args: { ms: 500 } })`; tabs `chrome_execute({ sessionId, action: "tabs.list", args: {} })`; dialog `chrome_execute({ sessionId, action: "page.dialog.dismiss", args: { dialogId } })` (not Safari); download `chrome_execute({ sessionId, action: "files.wait_download", args: { downloadId } })` (not Safari); capture `chrome_execute({ sessionId, action: "capture.screenshot", args: {} })`; batch `chrome_execute({ sessionId, steps: [{ action: "page.click", args: { ref } }, { action: "page.wait", args: { text: "Ready" } }] })`.

## Support by browser

`chrome_status` lists profile actions/version; unlisted actions refuse, so choose another action/browser. Chrome/Edge options may differ by extension version. Check optional fields in `chrome_status {action,profileId}` `inputSchemaJson`.

Accept edits/Full access: typing, filling, writes and `page.commit`/form sends (also page-started POSTs) skip send cards. Uploads and `close_browser` keep cards in Accept edits; Full access skips. Browser/vault grants stay separate.

| Where | Actions |
|---|---|
| Every connected browser | `page.type`, `page.select`, `page.check`/`page.uncheck`, `page.commit`, `page.wait`, `page.wait_for`, `page.read` table/list/link CSV/xlsx export, `media.*`, `page.highlight`, rich clipboard, `console.read`/`console.clear`, `page.errors`, `network.list`, `tabs.emulate` sizes, `page.back`/`forward`/`reload`, `page.right_click`/`page.middle_click`, `clipboard.write` |
| Chrome/Edge only | `bookmarks.read`, `bookmarks.edit`, `bookmarks.remove`, `history.read`, `history.delete`, `tabs.group`/`tabs.group_update`/`tabs.ungroup`, `network.intercept`, `files.drop`, `webmcp.list`, `webmcp.call`, `extensions.*`, `notifications.*`, `page.wait {networkIdle}` (arguments from `chrome_status {action,profileId}`; `bookmarks.remove`, `history.delete` and `webmcp.*` need Full access); `tabs.emulate` `colorScheme` light/dark also in Firefox |
| Firefox, Safari, Vibe Work browser; Chrome/Edge when listed | `page.read {selector}` (CSS/XPath/alt/title/test id), `page.select {values}` (multi-select), `page.reload {bypassCache}`, `page.inspect`, `page.errors.clear`, `page.drag {path,holdMs,button}` (pointer path/hold/long press), `cookies.change {operation:"clear"}` (Full; clears all paths, parent-domain and partitioned cookies). Otherwise use `page.find` by label/role/text; older extension returns EXTENSION_UPDATE_REQUIRED |
| Not in Firefox | `page.double_click`, `page.triple_click`, `tabs.pin`, tab groups, `tabs.audio`/`tabs.mute`, bookmarks, history, `files.drop`, `network.intercept` |
| Not in Safari | page dialogs (`page.dialogs`, `page.dialog.*`), `auth.basic`, downloads (`files.download`, `files.wait_download`, `files.list_downloads`, `files.save_pdf`), `network.headers`, `network.body`, and the Chrome/Edge-only row |
| All four when listed | `recording.video.start {tabId,maxSeconds}`: own tab, VP8 WebM, no audio, ≤300 s (default 60), ≤1,200 frames. `recording.video.stop {filename}` saves in chat folder; `{discard:true}` drops. Start and stop in the same turn; the turn's end discards it. Protected frames end capture; Stop saves prior safe frames. Pause, the user's Stop, permission downgrade or encoder loss discards. Firefox/Safari use guarded screenshot frames. Without video, `recording.start/stop` make action-screenshot GIF, no audio |

## Profiles and browser sessions

Picked default until first use; another profile prompts. One external profile/chat until close or Stop/release; Vibe Work browser works in parallel. `chrome_status` lists `selectedProfile`/`profileChoices`; receipts give `profileId`/`profileName`. Chrome/Edge IDs differ; renames change labels only. If unavailable, reconnect or choose a profile. Stop unconfirmed; try another browser and hand-close the old agent window. Other unresolved releases block switching. Pairing changes need extension approval; IDs reconnect after updates.

Completed turns retain a session after visual release. Stop/chat close/app exit/30 min idle ends it; questions hold expiry. Chrome/Edge/Safari leave tabs open on Stop/idle/chat deletion (`controlEnded` vs `windowClosed`); Firefox closes its owned window when no chat or personal tab needs it.

Pause holds browser calls; Resume/new user message allows work after a fresh read. Chrome/Edge: Ctrl+Shift+9 Pause/Resume, Ctrl+Shift+8 Stop (Command on Mac); adjustable in extension shortcuts. Agent work exits fullscreen; Pause restores it.

## Hand-over to the user

Open user question holds capture/actions; page stays open. Confirmed answer resumes; Skip holds until new message; Stop cancels, and late answer cannot resume. For sign-in/passkeys/biometrics/CAPTCHAs, then reread.

## Tabs and windows

| Action | Arguments | Rule |
|---|---|---|
| `tabs.context` | `{}` or `{tabId}` | `{}`: open tab titles/addresses without window handover; `{tabId}`: bounded page text. Excludes other chats; no activation/ownership change. Firefox sees agent window only |
| `tabs.inspect_other` | `{tabIds:[23,24]}` | First list tabs; inspect listed IDs. Multi-tab ordered `results` give `tabId`, outcome/reason code (`reasonDescriptions`); page details untrusted. For large output, `resultFormat:"flat"` puts status/reason on each row, omitting details |
| `tabs.pin` | `{pinned,tabId?}` | Owned window, negotiated; receipt gives actual pinned state/met. Refuses personal tabs outside window |
| `tabs.group` / `tabs.group_update` / `tabs.ungroup` | `{tabId?,groupId?,title?}` / `{tabId?,title}` / `{tabId?}` | Title writes need Accept edits/Full; untitled grouping is ordinary. All window tabs must belong to chat. Ungroup needs fresh inventory; missing readback is unknown |
| `tabs.create` | `{url,active?}` | Chrome/Edge: new tab becomes session tab, active by default; `active:false` only if none |
| `window.focus` | `{tabId?}` | Focus owned window, keeps tab; focus/met |
| `windows.list` | | Native focus/geometry |
| `window.close` | `{windowId?}` | Closes exact owned-window snapshot (≤32 tabs Chrome/Edge/Safari, 128 Firefox), never personal/other-chat tabs. Receipt: `windowClosed`, `allOwnedTabsClosed`, `closedTabs`, `skippedTabs`, `remainingTabs`, reasons; `met` = closed. Personal/moved/changed/new tabs stay; empty window left open gives windowClosed:false. Missing confirmation is unknown: inspect tabs before continuing; do not repeat automatically |

Popup receipts retain opener. `popups.closedCount` counts confirmed closes once; `openCount` unknown until inventory; `trackingTruncated` marks full set. After close, `popupContinuation` checks same opener document/origin/window. Confirmed return updates target: reread before input. Changed/closed/moved/other-chat openers unavailable; no unrelated tab selected. Stop, selection or permission change cancels pending return.

Focus IDs differ: `chrome_execute {sessionId,action:"window.focus",args:{tabId:23}}` uses browser tab ID; Vibe Work browser's `browser_act {action:"window.focus",windowId:"..."}` uses window ID. Check tool schema.

## Input

| Action | Arguments | Rule |
|---|---|---|
| `page.resolve_point` | node | Short-lived visible-node `pointId` (Chrome/Edge/Firefox) |
| `page.move`, `page.wheel` | `pointId`; wheel `deltaX`/`deltaY` px | Rechecks node/geometry; reports native event/offsets. Covered/changed points refuse; child-frame points use frame element actions |
| `page.focus`, `page.blur`, `page.insert_text` | `pointId` (Chrome/Edge), ref (Firefox/Safari) | Insert replaces selection, keeps surrounding text/markup, sends beforeinput/input without keys, reports focus/value. Sensitive/replaced/canceled fields refuse or return met:false with reason |
| `page.wait_for` | `selector`, state attached/detached/visible/hidden, `timeoutMs` ≤20000 | Read-only; hidden remains attached; timeout = met:false; ambiguous/invalid selector gives reason |
| `page.scroll_into_view` | `{selector,tabId?}` | Unique main-document element; bounds/offsets; hidden/ambiguous does not scroll |
| `page.highlight` | `pointId` (Chrome/Edge), ref (Firefox/Safari), `clear:true` | 1500 ms outline; no input/focus |
| `page.key` | key | Page keys/editing shortcuts in every browser. Browser/system chords (Cmd+Q/W/T/N/Tab/Space/H/M, Ctrl+Cmd+Q, Alt+Tab, reload/location/function keys) refuse before input; use named action or ask user. Safari editing chords need focused editable field. Copy/cut/paste remain Full-only. Private-use function-key characters refuse; use supported named page key |

Page reads withhold protected values (passwords, card/security/expiry, masked inputs), including foreign-language labels; user fills or `auth.fill` uses vault. One-time codes are ordinary readable values for user. Chrome/Edge `page.type` into page-marked one-time code needs Full; CSS-only masking is not recognised.

To save a password or visible key from Your Chrome or Edge, use `browser_capture_secret` with `target`, this chat's `sessionId`, the `tabId` and the retained `page.read` ref. The private helper puts the value into the vault path without returning it in a tool result; an older helper refuses. Card number, security code, expiry and PIN refs are refused.

## Clipboard, site data and retries

`clipboard.read_rich {mime}` / `clipboard.write_rich {mime,text|base64}` require Full in every browser. MIME text/html (text, ≤60000 bytes) or image/png (base64), ≤256 KiB. Writes read back clipboard and byte match; PNG reads return image; temporary files stay private and are removed. Chat mode must be Full because write also reads back; lower-mode write approval cannot authorize readback.

`storage.change {operation:"clear",area:"local"|"session",tabId,origin}`: Full only, exact HTTP(S) origin, all browsers. Rechecks after 300 ms; returns `before`/`remaining`/`cleared` counts, no values. Repopulated = failed; missing readback = unknown. Stop/permission/origin changes refuse before mutation. Local clear keeps session storage; session clear keeps other tabs' stores; other sites excluded. Inspect failed/unknown receipt before continuing; never repeat clear automatically.

Transport retries with same authenticated call ID reuse one-use decision or original `requestReplay` result; changed input refuses. Interrupted requests/evicted results never redispatch. Deliberate new action gets new ID. Cached site-secret results still need current Full access.

## Chrome/Edge

- `chrome_status` lists `page.read {selector:{kind,value,index?}}` (zero-based, open shadow roots); `page.select {ref,values:[...]}` (`[]` clears, synthetic input); trusted date/time/month/week/datetime-local keys via `page.type.dateKeys`/`route:"keyboard"`, colour/clear via synthetic setter. `page.drag {ref|x,y,path:[{x,y,durationMs?}],holdMs?,button?}` releases in frames. `tabs.create {reopenTabId}` reopens a chat-closed tab without history; local/intranet/file refuse.
- Protected fields yield `[withheld]`/`valueWithheld`. On that page scripts, `page.add_style`, `storage.read`, `cookies.read`, `console.read`, `page.errors`, `network.body`, unredacted `network.headers` refuse (`protectedValuesWithheld`); visible fields block capture/recording. A clean page on the same site works. Never hide, re-fetch or read files/logs for withheld values; tell the user. Use `page.read`, `page.type`, `page.click` or vault `auth.fill` there.
- `extensions.status {tabId}`: state/version, missing permission/file-URL grant; `chrome_status` shows off/disconnected. `extensions.list {tabId}`: others' version/enabled. `notifications.create {tabId,id,title,message}`, `.list {tabId}`, `.clear {tabId,id}`: verified chat notices; create/clear in Accept edits, diagnostics in both modes.
- `capture.screenshot {labels:true}`: ≤12 visible controls labelled on viewport PNG; numbers are executable refs, locations checked before/after; page unchanged, inline only.
- `capture.screenshot {compare:"before"}` stores chat/tab PNG baseline; `compare:"after"` returns image, changed-pixel share/bounds. Same viewport/scale/origin; RGBA changes include animation; ≤8 baselines.
- `page.read` export: tables need `args.ref`; `args.interactiveOnly:false` shows table/list; cursor continues rows. Put `extract:{header:false,...}` and `saveTo:"file"` at `chrome_execute` top level, outside `args`; first continuation row needs `extract.header:false`. Columns are positional; CSS/relative-column queries: Vibe Work browser only. Saved rows cover returned limits.
- `page.add_style {css,tabId?}` (all four) needs Full and `raw.execute` document/vault exclusion; returns rule count. `console.clear {tabId?}` clears retained view; later messages stay, `page.errors`/filters/paging separate.
