# Browser control

Vibe Work works with Your Chrome, Your Edge, Your Safari, Your Firefox and the Vibe Work browser. Chrome and Edge connect through a paired local helper and extension; Safari has its own extension, and Firefox opens an agent window. The Vibe Work browser is part of the app. App preview is separate.

## Setup

Choose **Connect Chrome** in Tools or Settings > Browser > Your Chrome. On Windows and macOS, Chrome asks you to enable the Vibe Work extension. If Chrome was already running on macOS, restart it when the card says **Restart Chrome**. On Linux, the button opens the extension's Store page in Google Chrome; choose **Add to Chrome** and accept Chrome's prompt. Snap and Flatpak browsers and other Chromium browsers are not supported.

Vibe Work opens the extension’s pairing page. When the extension asks to pair, a Vibe Work dialog asks **Connect Chrome to Vibe Work?**; choose **Connect**. With an extension version that supports it, pairing finishes by itself: the page checks that it is this Vibe Work in this Chrome profile, pairs, and closes once Chrome is connected. Otherwise, or when anything does not match, the page asks as before: compare its connection identity with the card, then choose **Pair Vibe Work**. A Chrome already paired with another Vibe Work always asks before it is replaced. The card follows the connection and shows **Connected** when Chrome is ready; after pairing, a closed Chrome shows **Connected when Chrome is open**. New chats can then use Chrome within their access mode. Settings keeps **Use my Chrome** and Remove. Chrome's installation grants are separate from chat permissions.

If Chrome turned the extension off, for example after an update that asked for new permissions, the card shows **Turn on in Chrome**; turn it on on Chrome's Extensions page. When this Vibe Work needs a newer extension, the card shows **Update the extension**. While the extension is in Google's review, the card shows **Extension in review**. If Chrome has previously removed the extension or cannot fetch it, choose **Connect Chrome** again to open its Store page. Private listings require an eligible signed-in Google account.

On macOS, you are asked once for permission when the helper reads a home folder or Chrome profile on an external drive.

Remove on **Your Chrome** disconnects only Chrome; Remove on **Your Edge** disconnects only Edge. The other browser keeps its connection.

## Reconnect a browser

If Vibe Work's browser connection credential is missing, choose Connect for that browser in Settings > Browser. This explicit action can restore the credential and ask you to pair again. A status check or an agent opening a window does not create a replacement credential. The Vibe Work browser needs no external connection setup.

## Access modes

Vibe Work offers Accept edits and Full access. Ask is retired in 0.1.20; chats saved in Ask reopen in Accept edits.

| Chat mode | Browser actions |
| --- | --- |
| Accept edits | Read, browse, type, fill and submit forms, choose options, answer page dialogs, drag/drop, save PDFs and manage this chat's tabs. Cloud OCR, starting the background browser, file uploads and closing a browser show their existing cards. Typing into password and sensitive fields is refused. |
| Full access | Also cookie values, site-storage values, clipboard text, captured network response bodies and unredacted diagnostic headers, site-data changes, page scripts, WebMCP tools, bookmark removal and history deletion. |

Form submissions run without a send confirmation in both modes. Vault sign-in works in both modes with its separate vault and site permissions.

Cookie values, local/session storage values, clipboard text, captured network response bodies and unredacted request/response headers require Full access in every browser, including the Vibe Work browser. Accept edits refuses these reads with a reason and instructions for switching modes. Captured response bodies can contain credentials that were never displayed on the page. Rendered page content, cookie names and storage keys remain ordinary reads. Action-specific browser and vault approvals still apply.

Each call and batch step checks the current mode. Opening a paired, closed Chrome or Edge runs without a card. Full-access-only actions refuse in Accept edits with a reason and instructions for switching modes. File uploads and closing a browser use their existing cards in Accept edits; ordinary typing, form filling and form submissions do not. Person-set tool rules and separate vault or browser grants still apply. There is no first-use card, per-site plugin list, separate Chrome level or tab-closing switch. Old level files are ignored.

Scroll results state when the page or selected scroll pane reaches its edge, including when another scroll cannot move it.

## Your own tool rules

Rules you write by hand in the Vibe config apply in both access modes, including Full access. A tool with `permission = "ask"` shows one card for that call, with the change shown for a file write; `permission = "never"` refuses it with a plain sentence. No on one of these rule cards refuses that call, and the turn can continue. No on Vibe's own approval card ends the turn. Stop and Quit close pending rule cards without running their steps. A wrongly written permission value is refused by Vibe at the start of the turn, with the tool name and allowed values. The agent's ordinary file tools cannot change the rule files, including files linked to another location.

For example, `[tools.vw_push]` with `permission = "never"` refuses Vibe Work's push tool even when Developer permissions are on. Full access does not override that rule.

## Windows and work state

A picker choice points the agent at a profile until it first uses an external browser. Before that first use, you
can change the choice, and the agent can use another eligible profile; the chat tells you when it used a different
profile from your pick. Its first successful external session locks that profile.

A chat uses one external browser profile at a time, alongside the Vibe Work browser. After that external session
closes, is released or disconnects, the chat can open a new connection in any supported browser or profile. The tab
picker offers the new choice after Vibe Work confirms the old connection has ended; an unfinished Stop keeps it
unavailable. If a delivered Stop remains unconfirmed for ten seconds, the session ends as disconnected and the chat says to close its agent window by hand. The tab and window are not claimed closed; a late browser acknowledgement may still complete cleanup. The chat can then open another browser. An unconfirmed opening also blocks another connection until the earlier session is confirmed ended. Browser permissions granted for the chat follow that chat to its next connection. Closing the sole agent window ends the external session; the chat says that the session ended because its window was closed.

The vault prompt waits until you answer; saying No answers only that call and the turn goes on, and the agent receives:
`Not run: the user declined this. Nothing was done, so report it as not done, never as done. Explain why it is needed for the user's delegated task.`

A chat can open an unfocused Chrome window. New tabs go there and are selected by default; your own tabs can also be used. Chat windows stay ungrouped, so closing one leaves no automatically saved tab group. While a chat's agent works in one of your windows, that window is the chat's until its session ends: another chat's agent is refused there. Stop ends work and leaves the window open. Deleting a chat ends its browser control and leaves its window and tabs open; close the tabs in the browser when you are done with them. Quitting the app leaves windows open and ends sessions. After Stop, the chat's Chrome calls are refused for the rest of that turn. When a turn finishes, its frame and action marker disappear after the browser confirms release. The session stays available for follow-up in the same window, with the same identity; browser work reacquires control before acting. Thirty minutes without browser work ends the retained session. Stop, closing the chat, quitting the app or closing its retained target also ends it; Stop and idle expiry leave the person's tabs open. After a Chrome restart or extension reload, the next call opens a fresh session. Reopening after a lost connection or an extension reload keeps the chat's selected tab when the same page is still open; previous page references and unfinished actions are not reused.

Extension 0.1.7 has Stop; extension 0.1.13 adds Pause and Resume in the frame. Stop remains pending until acknowledged. Connection loss is not a confirmed safe pause. While the agent works in a tab, a frame and a dock reading "Vibe Work is controlling this tab", with Stop, sit on the page; the dock moves to the top edge when it covers what the agent acts on. The frame, pointer and on-page Stop are courtesy indicators that websites can affect; app and extension state are authoritative.

While a chat's agent works in a browser, an agent control frame shows it: a coloured border and a top-centre line with the chat name, Working, Pause and Stop. Pause hands the browser back to you and pauses only the chat's browser access: the agent's next browser or App preview step waits while its other tools keep running, the chat says so, and Resume (in the chat, or in the frame for Chrome and Edge) or your next message in the chat lets it continue after it reads the page again; Stop stops the turn. In Chrome and Edge, while the agent works, the tab it opened does not take your clicks and typing, except on the frame's controls; it does again while paused or stopped. In the Vibe Work browser the frame and its controls sit in the app around the page, and the agent's own page, and a page you gave to the agent, does not take your pointer, wheel or keys (Tab still moves on) while the frame shows Working; your own pages and the App preview always do. In the agent's own Firefox window the frame has Pause and Stop (resume from the chat); that window still takes your input while the agent works. Its pill moves between the top and bottom edges when it covers an agent input target; if neither edge clears the target, the action is refused. Your own Firefox is never framed. Every chat's frame has the same colour by default; a chat's frame colour, once set, stays the same after a restart and in every browser. In the sidebar, a dot in the chat's frame colour named "Using Chrome" (or the browser it uses) marks a chat whose agent is controlling a browser.

Native Chrome input can activate a window. Screenshots first try without activation; a stalled compositor capture may briefly focus only its chat window and restore previous focus. The receipt records `focusedWindow`. Capturing an external tab never activates its window and can time out if Chrome does not composite it. Uninterrupted typing in a third window is not guaranteed.

When the agent asks you a question, it releases this chat's browser so you can complete a sign-in or challenge. Browser reads and actions wait for your answer; other chats can continue. Skip leaves browser work waiting for a new message. Stop cancels it without closing the page.

## Tools, files and context

`chrome_status {action}` returns an action's schema. `chrome_session` opens, gets, cancels or stops a chat session. `chrome_execute` accepts one action or up to 16 sequential steps within 25 seconds, stopping at the first refusal, failure, unmet condition or unknown outcome. A wait that times out prevents later steps from running. Every page-derived string, including errors and tab metadata, is marked as untrusted page content.

If an external browser session is stuck, `chrome_session {action:"close_browser",profileId}` takes the exact profile ID, ends this chat's session and frees the chat to open another browser. In Accept edits it asks for approval; Full access skips that card. For `firefox:agent` it closes only Vibe Work's separate Firefox window; for Chrome, Edge and Safari it first closes the tabs this chat opened in its own windows in this browser session, including a window from before the connection to the browser was lost (tabs you opened, moved or changed stay open), then requests this chat's normal Stop; your browser process and windows stay open. If Stop or an earlier window cannot be confirmed closed, the agent is told that tabs or an earlier agent window may remain open (including on later closes in that profile) and to tell you.

Reads support headings, lists, landmarks, tables, subtrees, depth, interactive elements and optional option lists. CSS-hidden text is excluded. Coordinates resolve nodes and frames before input. Screenshots support regions, scale, maximum dimensions and file output; large full pages are scaled. Console/network reads are filtered and paged from bounded per-tab buffers. Headers redact cookies, authorization and set-cookie by default. Known vault authorization headers stay redacted even at Full access.

The Vibe Work browser records guarded page screenshots to WebM when the app's encoder supports VP8, up to five minutes or 1,200 frames, without audio. Pause holds capture; your Stop discards it. If video encoding is unavailable, the result offers an action GIF.

Screenshots, PDFs, response bodies and requested GIF or WebM recordings land in the chat's `chrome-files` folder. Uploads use chat-relative paths or files selected for that chat in the extension. Handles cannot cross chats. Uploads allow up to 16 files of 32 MiB each; completed downloads copied into the chat folder are limited to 256 MiB.

Ask Vibe Work on selected text adds a chip to that window's chat, or New chat. With extension 0.1.7, the same menu also shares a page, a link or an image. Pages add their URL, title and current selection and hand the window to the chat. Links and images add their addresses and source-page details without opening or downloading them. The composer's Chrome tab picker adds URL, title and current selection. The agent lists and acts in your tabs within the chat's mode; other chats' tabs are not listed to it and are refused. Neither sends a message automatically. WebMCP tools require Full access and a supporting Chrome page; absence is reported cleanly. Scripts can target a chosen frame. Only the chat's own window can be resized.

With Full access, the agent can clear local or session storage for an exact site in Your Chrome or Your Edge and check how many entries remain. This does not clear other site stores or all cookies. The Vibe Work browser also requires Full access for clearing site data.

## Limits

In the Vibe Work browser, card, PIN and password values stay masked while the rest of the page stays usable. A page script that reaches a protected field can have its result withheld. An earlier protected page does not block tools on a later clean page on the same site.

Saving a page's password or key to the vault is available in the Vibe Work browser. Card numbers, security codes, expiry values and PINs cannot be saved this way. In Chrome and Edge, saving from a page requires the extension and the helper to both support `vault.capture.v2`. The Store extension 0.1.21 supports it. If the extension lacks support, Vibe Work asks you to update it before requesting capture. This app has no Firefox or Safari page-to-vault capture route.

Form submissions are allowed in Accept edits and Full access. Delayed work may not be attributed to the click. Receipts describe observed effects, not completed business transactions; unknown outcomes are not replayed.

Vault preparation occurs before the running tool call. Passwords never enter tool arguments, receipts or logs. An iframe field must share the top-page origin and a verifiable same-origin POST form; a formless field without that evidence is refused. HTTP basic sign-in uses the vault, a fixed app label and secure destinations or loopback.

Chrome internal pages cannot be driven. The agent can navigate to PDF, HTML and image files in the chat's first folder when that file is allowed for the chat and **Allow access to file URLs** is enabled for the extension in Chrome or Edge. Other file URLs are refused. The PDF viewer returns its source URL for download. Unsupported frame transforms and custom cross-frame drags are refused. Site permission prompt detection remains incomplete; action deadlines still apply. Native Save as and browser security prompts can require direct interaction. Browser control adds no saved-workflow scheduler.

## Network

With an extension version that supports it, Your Chrome and Your Edge allow local addresses with the normal per-site permission: localhost, local development servers, private networks, link-local addresses, `.local` names and router pages. Navigation, redirects, frames, downloads, page requests and background workers use the browser's normal network behavior. Browser security and local-network permission prompts still apply. Cache and plain HTTP work normally.

Site permissions, chat access modes, tab ownership, password protection and Stop still apply. Local addresses need no Developer switch.

In the Vibe Work browser, a page from the web that loads something from this computer (including through this computer's own network addresses) or your local network asks you first: Allow or Block, remembered for that site (Settings › Browser › Sites that can reach your local network). The request waits for your answer for at most a minute; no answer refuses it. Opening a local address yourself, or a page you opened on this computer or your network, is not asked; neither is a local page (an address or `localhost`) loading from its own address after a link led there. Vibe Work's own ports (its Debug API, its proxy listeners and every other listener of the app) are never reachable from any page, also after Allow. A frame inside a page is asked like the page's other requests, also when it navigates to this computer; only the page's own top-level navigation is not asked. On macOS an allowed site covers that site's own frames, never a frame of another site inside its page. The App preview reaches only servers that a chat runs now (listening and attributed to a chat), never a reserved free port or another port on this computer.

Your Chrome and Your Edge require extension 0.1.7 or later.

Media downloaded by Vibe Work outside a browser retains its separate address checks, including private-address refusals and the existing exceptions for the current page's own local resources.

Remove in Your Chrome removes the helper setup and any extension-install registration it created. Chrome and its windows remain. Chrome may remove an externally installed extension when it next checks the registration; you can also remove the extension in Chrome.

## Your Firefox

Turn on **Use my Firefox** in Settings > Browser > Your Firefox. When a chat opens a Firefox browser session, Vibe Work automatically opens its separate, empty-profile Firefox window if needed; no manual launch step is required. The Connection row shows Off, Ready or Window open. Firefox must be installed and version 159 or later. Browser actions keep their normal access-mode checks. Stopping a session or ending its chat closes its owned tabs; windows with personal or other-chat tabs stay open. When no other chat or personal tab needs it, the owned process closes and its sign-ins end. Other programs on this computer can also control this Firefox.

## Your Safari

On macOS, Settings > Browser > Your Safari connects Safari through the Safari extension inside Vibe Work. Turn on **Use my Safari** and choose **Open pairing page**; turn on the Your Safari extension in Safari's settings if Safari asks, then pair from Safari's toolbar (Your Safari, then Pair) after comparing its identity with Vibe Work. Your Safari has its own switch, separate from Your Chrome and Your Edge.

Access modes, the chat's own window, handed windows, tab closing and Stop work as in Your Chrome. Safari supports native date, time, number, color and range fields, text regions and checkboxes with the resulting value or state read back. Safari supports fewer actions overall; the agent sees which in its status. A key the agent presses in Safari reaches the page with its own `key`. A letter or digit carries the `code` of its key on a US keyboard, as in the other browsers. Insert and other characters arrive with code `Unidentified`: Apple keyboards have no Insert key, and Safari reports a PC keyboard's Insert as `Help`. Vibe Work does not open Safari for the agent: keep Safari open while it works. Safari's own website permissions decide which public and local pages open. **Remove…** removes the Safari connection from Vibe Work.

Agent actions in rich editors and generic drag need Safari 26 or later.

The Vibe Work browser can focus or blur an observed control and insert text at its current selection without clearing the surrounding text. Insertions send input events without keyboard events, and the final receipt checks the resulting value.

Browser waits can distinguish an element becoming hidden from leaving the document, and can wait for DOM readiness, a particular address, or a bounded delay. A timeout reports that the condition was not met.

The Vibe Work browser can scroll a particular pane on either axis and read its current position and edges without moving the surrounding page.

Open-tab context lists titles and addresses and reads a selected page without activating it or taking over its window. Other chats’ tabs are excluded. Firefox exposes only its connected agent window; separate personal profiles are outside that connection.

Chrome and Edge can pin or unpin the agent’s own tabs and report their actual pin state. Personal tabs outside the chat’s owned window keep their pin state.

Chrome and Edge can focus the chat’s window while keeping its current active tab.

Chrome and Edge can group the agent’s tabs, name their groups, and remove a tab from its group. A window containing personal or unobserved tabs is refused for group changes. Group removal is confirmed from a fresh tab inventory. Accept edits and Full access include group title writes.

The Vibe Work browser blocks an identical agent input when an earlier native input was sent but its result could not be verified. Reading the page again does not erase that unresolved outcome.

The Vibe Work browser can move the pointer to an observed point or control without clicking, including canvas and SVG targets. Changed or replaced targets require a fresh observation.

An observed point can be resolved to its current target without clicking or moving the pointer. Covered controls and changed frame geometry are refused.

`page.resolve_point` returns a short-lived pointId for a visible node in an owned Chrome, Edge or connected Firefox tab. `page.move` and `page.wheel` use that pointId, recheck the same node and geometry, and report the observed native event and actual scroll offsets. Wheel accepts deltaX/deltaY in pixels. Covered or changed points refuse before input; points inside child frames use existing frame element actions.

`page.focus`, `page.blur` and `page.insert_text` use pointId in Chrome/Edge and an observed ref in Firefox. Insertion replaces the current selection, preserves surrounding text and editable markup, sends beforeinput/input without key events, and reports actual focus/value. Sensitive, replaced or canceled fields return a refusal or met:false with a reason.

`page.wait_for` in Chrome/Edge and Firefox polls one CSS selector for attached, detached, visible or hidden. A hidden element remains attached. Conditions are read-only and bounded by timeoutMs (up to 20000); timeout returns met:false, and ambiguous or invalid selectors return a reason.

`clipboard.read_rich {mime}` and `clipboard.write_rich {mime, text? | base64?}` use the native clipboard in Full access. MIME is text/html or image/png; HTML input uses text (up to 60000 bytes), PNG uses base64 (up to 256 KiB decoded). Writes read back actual content, PNG reads return an image, and active vault copies are withheld. HTML is supported on Windows, macOS and Linux X11; the current Wayland backend refuses HTML with a reason and supports PNG/plain text. The chat mode itself must be Full access because writes also read clipboard content back; a write approval in a lower mode cannot authorize that readback.

The Vibe Work browser, Chrome, Edge and connected Firefox can report the chat’s window size and focus without bringing it forward.

On Windows and Linux the Vibe Work browser can send wheel input at an observed element or point and report the actual scroll position. A covered or replaced target is refused. On macOS, ordinary scrolling remains available; native wheel input reports that its delivery route is unavailable.

`page.scroll_into_view {selector,tabId?}` brings one unique main-document element into view in Chrome, Edge or connected Firefox and returns actual bounds and scroll-container offsets. Hidden or ambiguous selectors do not scroll. Safari’s current adapter refuses this route; ordinary scrolling remains available.

In your own Firefox, choose **Connect** next to Ask Vibe Work in Settings > Browser > Your Firefox and add the Vibe Work add-on when Firefox asks (Firefox 153 or later; on Linux also Ubuntu's Snap Firefox); when the add-on has reached Vibe Work, choose **Pair Firefox** in the same card. Nothing has to be pressed inside the add-on. If this Firefox is already paired with another Vibe Work, change it in the add-on instead (open it from the Firefox toolbar and choose Pair with Vibe Work). Add-on 0.1.8 and later connect when Firefox starts and update themselves; with add-on 0.1.7, choose Connect once to get the current one. Then right-click a webpage, link, image or selected text and choose **Ask Vibe Work**. A page adds its URL, title and current selection; links and images add their addresses; selected text adds the text. The add-on only sends what you choose: the agent cannot open, list or read your Firefox tabs, and a shared page does not become the chat's tab. The agent's own actions stay in the Firefox window Vibe Work opens. On macOS, Connect opens the add-on in your running Firefox.

In Safari, right-click a webpage, link or image and choose **Ask Vibe Work** to add it to the app. Sharing requires website access and Safari 18.4 or later, and checks the document where the menu opened. A page already open when the extension is updated may need a reload before sharing.
