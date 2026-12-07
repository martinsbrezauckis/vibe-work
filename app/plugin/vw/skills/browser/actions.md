# Browser action arguments

`browser_act {action, tab?, ...}` takes direct arguments. Refs come from the latest `browser_read`; stale refs refuse. Accept edits and Full access run form sends without a card, including page-triggered POSTs during input; uploads keep their card in Accept edits.

After an argument refusal, correct the shape before retrying. `wait` takes `selector`, `text`, `ref`, `url`, `load` or `ms` directly, never `condition`. An element wait needs a selector or fresh ref. External browsers use nested `chrome_execute.args` and `page.wait_for`.

E.g.: page `browser_act({ action: "navigate", url: "https://a.co/" })`; read `browser_read({ find: "Send" })`; input `browser_act({ action: "click", ref })`; element wait `browser_act({ action: "wait", selector: "#ready", state: "visible" })`; text wait `browser_act({ action: "wait", text: "Ready" })`; tabs `browser_act({ action: "list_tabs" })`; dialog `browser_act({ action: "page.dialog.dismiss", dialogId })`; download `browser_act({ action: "files.wait_download", downloadId })`; window `browser_act({ action: "window.focus", windowId })`; capture `browser_act({ action: "capture.screenshot" })`; batch `browser_act({ steps: [{ action: "click", ref }, { action: "wait", text: "Ready" }] })`; advanced `browser_act({ action: "cookies.metadata" })`.

## All actions

| Group | `action` names |
|---|---|
| Pages, tabs | `navigate`, `back`, `forward`, `reload`, `list_tabs`, `inspect_tabs`, `close_tab` |
| Input | `click` (same as `page.click`), `page.double_click`, `page.right_click`, `page.middle_click`, `page.triple_click`, `hover`, `drag`, `move`, `wheel`, `resolve_point`, `scroll`, `scroll_position`, `type`, `insert_text`, `focus`, `blur`, `select`, `check`, `press`, `upload`, `form`, `highlight`, `wait` |
| Dialogs, sign-in | `page.dialogs`, `page.dialog.accept`, `page.dialog.dismiss`, `page.dialog.prompt`, `auth.basic`, `fill` (skill item 6) |
| Downloads | `files.download`, `files.wait_download`, `files.list_downloads`, `files.save_download` |
| Windows, screenshots | `window.open`, `window.focus`, `window.close`, `window.list`, `window.resize`, `capture.screenshot` |
| Batch | `{steps: [...]}` |
| [advanced.md](advanced.md) | `tabs.emulate`, `recording.start`, `recording.stop`, `recording.video.start`, `recording.video.stop`, `cookies.metadata`, `cookies.read`, `cookies.change`, `storage.metadata`, `storage.read`, `storage.change`, `clipboard.read`, `clipboard.write`, `clipboard.read_rich`, `clipboard.write_rich`, `media.read`, `media.play`, `media.pause`, `media.seek`, `media.mute`, `media.transcript`, `tabs.audio`, `tabs.mute`, `console.read`, `console.clear`, `page.errors`, `page.errors.clear`, `network.list`, `network.headers`, `page.inspect`, `raw.execute`, `page.add_style` |

## Pages, tabs and input

| Action | Arguments | Rule |
|---|---|---|
| `navigate`, `back`, `forward`, `reload` | `{url}`; reload `bypassCache:true` | Reload receipt gives page/loading state |
| `list_tabs` | more: `tab: result.nextTab` | `tabs`: id/site/owner/active/suspended; title/URL in `untrustedPageContent.tabs` |
| `inspect_tabs` | `{tabs: ["tab-id", "tab-id"]}` | Up to 16 listed IDs; ordered `results` give status/reason; page details in `untrustedPageContent.tabs` |
| `close_tab {tab}`, `hover {ref}`, `drag {ref, to}`, `check {ref, checked}`, `press {key, ref?}` | | |
| `click` (= `page.click`), `page.double_click`, `page.right_click`, `page.middle_click`, `page.triple_click` | `{ref}` or `{x,y,ref?}` (viewport CSS px); `modifiers: ["Alt", "Control", "Meta", "Shift"]` | Checked native input; failure after dispatch may have acted: do not repeat blindly |
| `type` | `{ref,text,submit?}` | Replaces text; submit presses Enter; `clear:false` inserts like `insert_text` |
| `insert_text`, `focus`, `blur` | `{ref,text}` / `{ref}` | Insert at selection without key events, keeps surrounding text, reads back value; focus/blur verify focus. Secret fields unavailable |
| `select` | `{ref,value}` or `{ref,values}` | Multiple native options; `values:[]` clears |
| `upload` | `{ref,paths}` | Chat folder files; `paths:[]` clears; file pickers never open for agent |
| `form` | `{fields: [{action:"type",ref,text}, {action:"select",ref,value}, {action:"check",ref,checked}, {action:"uncheck",ref}]}` | 1–16 fields, all checked first and read back; failure stops later fields. Submit separately. Highest shared field access applies |
| `wait` | `selector` or `ref` + `state: attached\|detached\|visible\|hidden`; or `text`, exact `url`, `load: interactive\|complete`; `timeoutMs` 1–15000; `ms` 1–10000 = delay | Receipt says if observed; selectors use main document; refs keep frame/node |
| `scroll`, `scroll_position` | `x`/`y` deltas or `direction` (left/right too) + `amount`; `{ref}` scrolls into view | Ref selects pane, else document; `scroll_position` reads offsets only. Receipt: offsets, extents, edges, movement |
| `move`, `resolve_point` | `{x,y}` from latest observation or `{ref}` | `move`: pointer without button; `resolve_point`: target ref/bounds, no input. Node/frame/geometry/hit target must match, even canvas/SVG |
| `wheel` | `{ref?,x?,y?,deltaX?,deltaY?}` integers ±20000, one nonzero | Native wheel; node/frame guard, offsets. On macOS without verified geometry use `scroll` with pane ref |
| `highlight` | `{ref,clear?}` | 1500 ms outline; no input/focus |

Native dates take `YYYY-MM-DD`; text datepickers use displayed format. Reads show text, validity and messages.

Native input needs Vibe Work in front; it does not focus itself. If behind another app, minimized or in tray, ask the user to bring it forward, read, then retry. Exception: with the user's setting "Let the agent use the browser while Vibe Work is hidden" (Settings > Browser), a window that is hidden, minimized or in tray still accepts text entry on every platform and page keys on Windows and macOS. Pointer input (click, move, wheel) never runs hidden, and a window only behind another app still has to be brought forward. A refused action sent nothing.

Text entry, `insert_text` and page keys use trusted native keyboard events and settled read-back. Changed document/focus refuses input; never retry interrupted dispatch. After failure or unknown result, read before acting. Never repeat unresolved native input in the same document, even after reading. Native select popups and date/colour picker keys give no receipt: use `select` or the field's value action. On macOS/Linux use `select` for dropdowns: agent clicks/keys opening the system list refuse first. Only the user can use an open menu; ask them to close it before `select`. Clipboard shortcuts bypass the protected clipboard and refuse; use `clipboard.read`/`clipboard.write` and `insert_text`. Copy/cut/paste remains Full only.

## Reading options (`browser_read`)

| Option | Rule |
|---|---|
| `selector: {kind: "css"\|"xpath"\|"alt"\|"title"\|"testId", value, index?}` | Refs, `matches.count/complete`, exact attributes; CSS enters open shadow roots; XPath uses document semantics; `index` selects first 200 matches (zero-based, document then frames). Unreadable frames/capped scan = incomplete. No `find`/cursors |
| `ref` | Retained subtree (open shadow roots); frames have own refs; `textPage` pages it. Replaced root requires fresh read |
| `extract: {kind: "table"\|"list"\|"links"}` + `saveTo: "csv"\|"xlsx"` | Saves rendered rows in chat folder. `extract.selector` picks roots/items; list columns `{name,selector,attribute:"text"\|"href"}`; table columns positional; `extract.index` selects across frames. Receipt: files, rows, sources, coverage. `appendFrom` adds collection pages; `deduplicate:true`; every export makes new files. CSV formula-like cells stay text; xlsx cells have no formulas |

Selector queries use a redacted DOM snapshot. Protected fields expose identity/label/state, not other attributes or editor text. Secret and hidden text are absent; interaction-state CSS pseudo-classes unavailable. Extraction excludes secret editor text, even in a selected parent.

## Dialogs, sign-in and downloads

| Action | Arguments | Rule |
|---|---|---|
| `page.dialogs` | | Held alert/confirm/prompt/leave-page/HTTP sign-in, even if JavaScript blocks. Click/navigation returns it; answer and read before retry |
| `page.dialog.accept`, `page.dialog.dismiss`, `page.dialog.prompt` | `{dialogId}`; prompt `{dialogId,text}` | Stop dismisses. Read/dismiss/prompt text and harmless alert accept need no Accept edits mode card. Dialog and resumed form POSTs need no send card |
| `auth.basic` | `{url,login,dialogId?}` (vault login name/id) | HTTP Basic with saved vault login needs separate site approval in either mode; challenge answer needs no browser card. Checks origin; credentials stay out of tool. After refusal read `page.dialogs`. Missing login: ask user to save/choose it in vault. Never put credentials in text or URL |
| `files.download` | `{url}` | HTTP(S), profile cookies; returns `downloadId`. Click lists `untrustedPageContent.downloads` |
| `files.wait_download` | `{downloadId?,timeoutMs?}` | ≤20 s default; `timedOut` = unfinished. Omit id only with exactly one chat download |
| `files.list_downloads`, `files.save_download` | save `{downloadId}` | Chat downloads. Complete files save to chat `downloads/`; save returns path. Failed/interrupted download has no complete file. Wait before use |

Accept edits runs GET downloads, listing, waiting and saving completed downloads without mode card.

## Windows and screenshots

| Action | Arguments | Rule |
|---|---|---|
| `window.open` | `{url?}` | One-page chat window; `windowId`, `tab` |
| `window.focus`, `window.close` | `{windowId}` | Accept edits; Stop/ownership checks; own chat only. Close a window to free a slot |
| `window.list` | | Focus, size, visible |
| `window.resize` | `{windowId,width,height}` | 400–4096 × 300–4096 content px; app window refuses |
| `capture.screenshot` | `{ref?}` or `{clip?: {x,y,width,height}}` (CSS px) | PNG of visible element/rectangle; neither = viewport. Scroll offscreen elements first. Vault rules apply; protected values refuse in every mode |

`file:` opens one PDF, HTML or image from chat's first folder, ≤32 MiB. Only that document is granted; other paths/linked local resources unavailable. `document_read` reads saved PDF if viewer lacks text.

## Batches and hand-over

`browser_act {steps: [...]}` runs 1–16 ordinary actions in order. Each gets normal access, consent, target and Stop checks. Ordered actual receipts stop on refusal, unmet condition, unknown outcome or execution/output budget. Site-secret reads need Full access before step one. No nested batches or automatic retry of remaining steps.

An open user question holds this chat's capture/actions; page stays open. A confirmed answer resumes. Skip holds until a new user message; Stop cancels, and a late answer cannot resume.
