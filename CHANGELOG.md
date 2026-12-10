# Changelog

All notable changes to Vibe Work. Versions follow [Semantic Versioning](https://semver.org/); dates are UTC.

## 0.1.26 (2026-12-10)

Built for Vibe 3.2.1 on Python 3.14.8.

- **Stop in the browser**: after you stop a turn, your next message can use the browser again without pressing Resume.
- **Failed reads**: failed background reads of Updates, saved-key offers, the chat log scan, slash-menu skills and incoming hand-offs show an error and a Try again button.
- **Heavy pages in Edge**: on Windows and macOS, after a read of a very heavy page times out, the chat can keep using Edge instead of being shut out for several minutes.
- Security and smaller fixes.

## 0.1.25 (2026-12-07)

Built for Vibe 3.2.1 on Python 3.14.8.

- **Heavy pages in Edge and Chrome**: a chat now keeps its browser connection while a large page loads slowly, instead of losing it.
- **Moving tabs in Chrome and Edge**: if you drag the only tab a chat is using into another window, the chat now pauses and waits for you, instead of carrying on in the tab you moved.
- **Handing a tab to the agent**: the Give control confirmation opens with Cancel focused, so pressing Enter right away does not hand over the tab.
- **Windows**: Stop no longer treats a helper agent that already finished as still running.
- **Firefox on macOS and Linux**: when Firefox is still linked to another Vibe Work installation, Settings offers one Reconnect button.
- **Connectors**: when a connector's server cannot be reached, Vibe Work now says so instead of showing a general error. Removing a connector's key says whether its programs stopped, and warns when it cannot confirm that.
- **Projects**: a folder opened through a link or shortcut now counts as the same project as the real folder, so its new chats no longer make a second project.
- **Updates**: if the network is not ready when Vibe Work starts (for example Wi-Fi or VPN that connects after sign-in), the automatic update check tries again for up to 10 minutes instead of waiting until the next day.
- Smaller fixes.

## 0.1.24 (2026-12-06)

Built for Vibe 3.2.1 on Python 3.14.8.

- **Browser while hidden**: the agent can keep using the built-in browser while Vibe Work is hidden or minimized. Turn it on in Settings > Browser; the tray shows which chats use it.
- **Your typing stays yours**: while the agent types in the built-in browser, your keys stay in the chat box (macOS and Linux).
- **Reconnect**: when a browser is still linked to an earlier Vibe Work installation, Settings > Browser offers one Reconnect button.
- **Long pages in Firefox**: the agent can now read the rest of a long page instead of stopping partway.
- **Vault**: system files such as .DS_Store or Thumbs.db no longer stop Vibe Work from starting.
- **Tools marketplace**: installs use your current Network settings, without a restart.
- **Linux**: the package installs wl-clipboard for copying on Wayland, and Settings offers Install where it is missing.
- **macOS**: requires macOS 14 Sonoma or later on Apple silicon.
- Smaller fixes.

## 0.1.23 (2026-12-05)

Built for Vibe 3.2.1 on Python 3.14.8.

- **Security update** of the bundled Vibe runtime.
- Smaller fixes.

## 0.1.22 (2026-12-05)

Built for Vibe 3.2.1 on Python 3.14.8.

- **Chats**: Stop ends the running command, and scheduled repeats work again after Stop or No. If a chat is stored in the other chat location, Vibe Work tells you where to look. In Accept edits the agent makes its own working copy without asking first, as Vibe does; an Ask or Never rule you set for it still applies.
- **Settings**: switch the proxy on or off, see where a plugin came from, and see which hooks are configured.
- **ShellX Cut**: add it directly from Connectors. If Cut is not installed, Vibe Work links to its download page; on Windows it can also download Cut, verify it and start the installer.
- **Small improvements**: Save picture adds .png on Linux, the first window fits the Windows work area, and macOS explains what Stop ended. Never rules name the tool. A proxy you save now applies right away to dictation and key checks.
- **Chrome and Edge** use the browser extension 0.1.21 from the Chrome Web Store.

## 0.1.21 (2026-12-03)

Built for Vibe 3.1.5 on Python 3.14.8.

- **Changes** works like git: Revert restores a file to its earlier version, and deleting a file the chat created waits for your confirmation. Revert lists every file it will restore or delete, and files your project ignores are left alone.
- **Diagrams**: Open larger shows a chat's diagram in the side panel with zoom, Fit and Full size, and you can copy or save it as a picture.
- **Read prompts aloud** reads a question card's question and choices, including their numbers.

## 0.1.20 (2026-11-29)

Built for Vibe 3.1.5 on Python 3.14.8.

- **Access modes**: choose Accept edits or Full access. Ask is retired; chats saved in Ask reopen in Accept edits.
- **Your tool rules** apply in both access modes, including Full access. A tool set to ask shows a card for that call; a tool set to never is refused.
- **Rule cards** show one card per call on Windows, macOS and Linux. File changes are shown before you answer. Stop and Quit close pending cards; a late answer cannot allow the stopped work.
- **Linked rule files** stay protected from the agent's ordinary file tools. Other protected folders keep their specific explanations, and ordinary new project files remain allowed.
- **Full access** descriptions and confirmations name the exceptions: your Ask and Never tool rules still apply, and protected actions still need your permission.
- **Protected folders**: on Windows, commands with quoted paths to Vibe Work's protected home are refused with the specific explanation for that folder.
- **Configuration errors** name the setting, the file to open and how to repair an invalid tool rule, including when a chat resumes across a Vibe restart.
- **Thinking level**: if the configuration fixes it for a chat, Vibe Work says: "This configuration fixes the thinking level for this chat."
- **Large 4 notices**: after upgrading Vibe Work, the old unavailable-model notice clears when the chat's current model is confirmed. Warnings about genuinely missing models stay visible.
- **Model notices** suggest restarting once the connection is back if the provider could not be reached when Vibe Work started.
- **Your skills**: create, edit, switch off and delete personal and project skills in Settings. Review changes before saving. The agent needs your approval to change a skill.
- **Queued messages** stay in place while you edit them. Saving an edit through the Debug API keeps the message queued. Leaving the edit cancels your changes.
- **Loops** have Run now and, for interval loops, Edit actions. Run now starts when the chat is free, and the next scheduled run counts from that start.
- **Loops and scheduled runs** check the chat's saved model choice before sending. Vibe Work refuses the turn if that choice cannot be used.
- **Unread chats**: mark a chat as unread from the chat list. A confirmed unread mark stays put if a reply is lost.
- **Retry** reruns a failed or interrupted response with the chat's model and thinking level. You can also type `/retry` or use the Debug API.
- **Chat deletion** works after a chat has finished, including temporary chats and a chat just stopped.
- **Saved instructions** reach the model on the next message, even when the chat is busy or still being named.
- **Stuck chats**: Try again reopens the chat; Continue in a new chat keeps the same folder and access mode. Recovery keeps Vibe Work running, including on Windows.
- **Stop trying** ends a recovery attempt that is still waiting to start.
- **Chat responsiveness**: if Vibe stops during a request, chats leave the wait and explain that you can try again when Vibe reconnects. After the automatic Vibe restarts run out, your next Send or Retry starts a fresh Vibe without restarting the app.
- **Send** gives a plain explanation when a reply is still running: answer the pending approval or press Stop, then try again.
- **Chat names**: the agent can rename its own chat as the work takes shape.
- **Pull requests**: see their status, checks and review state in the chat header and Changes panel.
- **Browser tabs**: when the agent reads several tabs at once, each gets its own result, including a reason for an unavailable tab.
- **Browser forms** submit without a separate send confirmation in Accept edits and Full access.
- **Built-in browser forms** aimed at a new tab send in the current tab so their data arrives.
- **Pause** cancels a built-in browser click or typing that waits for the app window to come forward; without Pause it runs once when the window is in front.
- **Firefox popups** opened by a click appear in the agent's tab list and can be closed.
- **Firefox sharing add-on 0.1.9** says: "Use Ask Vibe Work to share a page, link, image or selected text." Its README explains which tab details and shared content it sends.
- **Protected fields**: page reads, scripts and screenshots keep card, PIN and password values hidden. A clean page on the same site stays usable in the built-in browser, Firefox and Safari; installed checks are still pending. Chrome and Edge Store extension 0.1.15 keeps the site block until a later extension update.
- **Browser connections**: choosing Connect in Settings can restore a missing connection credential and let you pair again.
- **Built-in browser** on Windows and Linux: the first read after navigation works while the window is minimized.
- **Page captures** stop fetching pictures and other media if their page closes, navigates or is replaced.
- **Vault unlock** defers an agent restart while a chat is busy or has saved loops, and tells you when the restart is deferred.
- **Vault lock** ends a waiting retry before it can send an old key to the model provider. Replacing the key also ends a retry using the previous key.
- **File searches** respect ignored files and say when protected matches were skipped. Agent file tools also protect the Vibe installation you selected.
- **Connection errors** distinguish Vibe Work's own failures from replies sent by a provider or a tool. An unreachable proxy or failed system proxy lookup ends the request with a reason. Refused requests say what to do next. If Vibe Work cannot confirm such an error, it shows a plain sentence instead of raw error data.
- **Proxy failures** end the agent's turn with a clear explanation. Closing open connections after a network change still needs testing in installed apps.
- **Vibe setup** gives a specific reason when Vibe Work cannot verify that Vibe can start.
- **Windows**: a restart notice uses a desktop notification, leaving the setup review available. Clicking the notification uses the same action as Open in the tray menu.
- **Linux AppImage**: includes the updated zstd 1.6.0 library.
- **Network changes**: on Windows and macOS, an answer interrupted by changed network or proxy settings ends with a clear explanation. Vibe Work does not automatically send that request again. This still needs testing in installed apps.
- **Proxy discovery on Windows**: a routine refresh of automatic proxy discovery no longer cuts off a running answer when nothing changed.
- **Uninstall on Windows** also removes Vibe Work's Firefox connection entry.
- **Windows file access**: a temporary chat's own folder is no longer mistaken for a protected folder when its Windows path has a prefix or mixed slashes. Your tool-rule files remain protected from ordinary agent file tools.
- **Screen readers on Linux**: if the desktop's accessibility service does not answer at startup, a notice explains that screen readers may not reach Vibe Work and suggests restarting the service or signing out and back in.
- **Offline model notices**: when Mistral's model list cannot be fetched at startup, a saved built-in Mistral Medium 3.5 choice stays visible without a false notice that another model is running.
- **Skill reviews on Windows** show shorter drive-letter folder paths when the shorter spelling names the same folder, including in saved reviews.
- **Background tasks on Windows** start more reliably. If Vibe Work cannot track a new task, it stops the task and gives the agent a plain explanation.
- **Side panel tabs on Windows** scroll without a scrollbar band. Selecting a tab brings it fully into view; you can also scroll the tabs with the mouse wheel.
- **Developer permissions**: the switch in Settings lists the features it enables: Git pushes, changes to other branches and command MCP servers.
- **Git pushes** made by Vibe Work send only the requested branch, even if Git is set to follow tags. The agent can request a push when Developer permissions is on.
- **Command MCP servers** can receive saved keys from the vault when they start. The keys stay out of the settings file.
- **Local network**: allow a site from Settings even if it never showed a request. A page refused by its own server keeps that explanation.
- **Edge clipboard on Linux**: when the system clipboard on a Wayland desktop cannot confirm an agent's clipboard write, the agent is told so and asked for a real click instead of reporting success.
- **Browser guidance** follows the connected browser and its extension version, with examples for common actions and a next step when a call is refused.
- **Vault access**: withdrawing a site's access also stops a sign-in already under way.
- **Safari window size**: resizing and resetting the window use the options Safari supports.
- **Safari input**: triple-clicks and drags use verified page positions. If the positions cannot be verified, no input is sent.
- **Browser recordings** show the agent's frame and controls in GIF and WebM. Full-page PNG screenshots hide them.
- **Firefox pairing** works from the add-on's page in Firefox Add-ons as well as its toolbar panel.
- **Firefox local pages** try both localhost addresses together, avoiding a wait when the site listens on only one.
- **Firefox shutdown** also closes an agent window that is still starting when Vibe Work exits.
- **Moved browser tabs**: a tab dragged out of a chat's Chrome or Edge window is no longer available to that chat. Using it in the receiving chat still needs a later Store extension update.
- **Local browser addresses**: the built-in browser refuses connections to Vibe Work's own private service ports.
- **Proxy settings**: unreadable saved settings or an unusable manual proxy stop affected requests with a repair sentence.
- **Chat updates** keep their event order when chats are copied or reconnected, avoiding false skipped-event warnings.
- **Dictation**: an unreachable proxy notice says what to check, tells you the text is kept and suggests trying the microphone again.
- **Reply speed**: model connections are reused when no proxy is set. The speed change is not yet measured in installed apps.
- **New chats** stay available during idle cleanup before their first save.
- **Worktrees**: remove a chat's copy after its chat closes. A copy used by another chat stays protected, including a chat started during the confirmation.
- **Agent help** describes the current access modes, tool rules, skills and browser actions. Refusal text gives clearer next steps.
- **Libraries**: a Delete confirmation started on one library no longer carries over when you select another library; that library's Delete asks again.
- **Settings errors**: Voice settings say why the microphone list could not be read. CLI sharing settings show a load error with Retry.
- **Unsaved text**: Vibe Work asks before discarding unsaved text in the feedback form, the file editor and the instructions and skills editors. Reloading one of your own skills keeps your text without asking.
- **Action errors**: copying a file path, opening a pull request or check link, and choosing a folder for the knowledge base or a command MCP server show a message when they fail.
- **Project pages**: Back and Forward are available only when there is a page to go back or forward to.
- **Network test**: certificate and connection messages name Vibe without an old version number.
- **Vault errors**: if saved sign-ins or a vault entry's key permissions cannot be read, Vibe Work reports the error instead of showing an empty or incomplete list.
- **Git settings**: if the saved Git settings file cannot be read, saving one repository's settings reports an error and leaves the file unchanged, so other repositories keep their settings.
- **Interpreter commands**: code passed on the command line to Node, Deno, Ruby, Perl or PowerShell, such as `node -e`, is no longer checked as a file name. Protected folders named in the code and file names after it are still checked.
- **Skill files**: a skill cannot contain two file names that differ only in letter case or in how an accented letter is encoded.
- **Browser profiles**: an offline Chrome or Edge profile in Settings has a Reconnect button.
- **Model replies**: Vibe Work waits up to two minutes for a Mistral chat response to start. A timeout gives a plain explanation. Stop asks Vibe to interrupt the turn. If the interrupt deadline expires, Vibe Work restarts Vibe and tells you when to try again.

## 0.1.19 (2026-11-26)

Built for Vibe 3.1.5 on Python 3.14.8.

- **Vibe 3.1.5**: the agent engine moves to Mistral Vibe 3.1.5.
- **Diagrams** are drawn in the background, so a diagram that takes too long is stopped with a reason and never freezes the chat.
- **Tools refresh** works while a command MCP server is switched off, and that server stays off.
- **macOS**: ordinary files with more than one hard link can be opened and searched.
- **Side panel**: when there are more tabs than fit, a fade shows which side has more.
- **Windows and macOS**: Vibe Work follows your system's automatic proxy setup (PAC), for its own connections and for the agent.

## 0.1.18 (2026-11-25)

Built for Vibe 3.1.4 on Python 3.14.8.

- **Diagrams**: every Mermaid diagram type is now drawn right in the chat by Vibe Work itself, from flowcharts and timelines to mind maps and charts. Wide diagrams keep a readable size and scroll sideways; very tall ones scroll inside their own area.
- **MCP servers**: Tools > Add MCP server connects any server by its address, with no sign-in, an API key, or the server's own sign-in.
- **Command MCP servers**: with Developer permissions on, you can also add a server that runs as a program on your computer. Vibe Work shows exactly what will run and asks you first.
- **Built-in browser**: when every browser slot is busy, a new page waits and opens by itself as soon as one frees.
- **Settings search** also finds the buttons and actions Vibe Work tells you to look for.
- **Status bar** shows the Vibe Work version next to the Vibe version.
- **Faster start**: the first screen loads less, and voice chat loads the first time you use it.
- **Buttons** in cards and Settings now look like buttons, and dialogs keep their buttons in view when the content is long.
- **macOS**: an app run from a read-only location, such as the opened disk image, now tells you to move it to Applications before it can update.
- **Models**: "Model changed" appears only when the model really changed.
- **PDFs**: reading a PDF no longer asks for a key you have already saved.
- **Settings > Browser** clears an old Edge error once Edge connects.
- **Keyboard**: switches show the focus ring like buttons do, and on Linux focus returns to the Developer permissions switch after its confirmation.
- **Very large diagrams** and too many waiting browser pages are refused with a reason instead of slowing Vibe Work down.

## 0.1.17 (2026-11-23)

Built for Vibe 3.1.4 on Python 3.14.8.

- **Firefox**: the agent opens its own Firefox window by itself, as in Chrome and Edge.
- **Firefox add-on 0.1.8**: add the extension, then pair it in Vibe Work Settings. It connects when Firefox starts and updates itself from now on.
- **Chrome and Edge**: Stop always ends the browser session, so the chat can use a browser again.
- **macOS**: an app started straight from Downloads now tells you to move it to Applications before it can update.

## 0.1.16 (2026-11-22)

Built for Vibe 3.1.4 on Python 3.14.8.

- **Vibe 3.1.4**: the agent engine moves to Mistral Vibe 3.1.4.
- **Access modes**: "Plan on a page" is no longer offered. Plans stay available in the Project tab and as a writing skill, and a chat saved in that mode opens in Ask.
- **Model choice**: a chat keeps the model you picked after a restart, and tells you when that model is no longer available.
- **Voice**: one-word answers to a question card are understood more reliably.
- **Windows updates** no longer stop part-way.
- **Connect Chrome and Edge** on Windows also repairs a browser connection left by an earlier install.

## 0.1.15 (2026-11-21)

Built for Vibe 3.1.3 on Python 3.14.8.

- **Models** come from Mistral's own list, so new models appear without a Vibe Work update.
- **Voice chat**: answer the agent's questions by voice, even while you work in another chat.
- **Voice**: approving a file change by voice now works, and when Vibe Work does not understand your answer it tells you what it heard.
- **Video recording** of the agent's work in every browser: built-in, Chrome, Edge, Firefox and Safari.
- **One external browser per chat**, next to the built-in browser: it locks only once the agent uses it, and closing its window ends the session.
- **Developer permissions** in Settings: the agent can ask Vibe Work to push your branch, with your sign-in staying in the app.
- **Local network**: when a site tries to reach your computer, the chat shows a card to allow or block it.
- **Import your setup** from other coding agents.
- **Safari** now shows the agent's frame with Pause and Stop, like the other browsers.
- **Pause and Stop from the keyboard** in Chrome and Edge (Ctrl+Shift+9 and Ctrl+Shift+8, Command on a Mac); a page in fullscreen leaves fullscreen while the agent works, so you always see it.
- **Firefox and Safari** handle embedded frames, drag-and-drop, popups and Stop more reliably.
- **Stop** ends only the turn you stopped: a scheduled `/loop` run or your next message works normally afterwards.
- **Windows**: the window stays responsive while the tray menu starts.
- **Windows**: an incomplete install or update now says so at startup and how to repair it.
- **Updates and the Vibe download** come only from their own servers; anything else is refused before it starts.
- **Project secrets** work on a computer without Git.
- **Chrome and Edge extension 0.1.15**: long pages, scrolling boxes, pages with background workers, long waits and drags work more reliably, and your clicks and keys stay blocked while the agent waits on a page.
- **Your Firefox**: a page that asks for a username and password signs in with a vault login without stalling the agent.
- **Windows**: Vibe Work and all its tools start on a fresh Windows without installing extra Microsoft runtimes; if a part of the installation is missing, Vibe Work and the agent say so and the installer repairs it.
- **If the window stops working** or never comes up at start, Vibe Work reloads or restarts it by itself and tells you; your chats stay.
- **macOS**: Vibe Work starts faster and its window responds right away.
- **Linux**: the window stays drawn when you open or close a side panel while the Orca screen reader runs, and voice chat opens the microphone the first time.
- **Voice chat** shows Listening only once your microphone sends sound, and tells you when it hears nothing.
- **Knowledge base** settings update live, a cloud drive place picks from your connectors, and each place can get a note.
- **Screen readers**: the command palette and Linux settings rows read correctly with NVDA and Orca.
- **Windows**: the title bar follows Vibe Work's dark mode.
- **Card numbers, PINs and passwords** stay hidden from the agent's page reads, captures and screenshots in every access mode.
- **Withdrawing a site's vault access** stops a sign-in that is already under way.
- **Tools > Skills** lists the skills for the selected chat right after a restart, or says why it cannot.
- **After the update**, chats you set to Mistral Large 4 keep it.
- **Linux (Wayland)**: when the agent copies text, Vibe Work checks that the clipboard really changed.

Vibe Work needs macOS 14 or later.

## 0.1.14 (2026-11-18)

Bugfix release. Built for Vibe 3.1.2 on Python 3.14.8.

- **Quit and Restart** ask first when an agent is still working; Restart is now in the tray menu.
- **"Allow for this chat"** now covers every browser the chat uses.
- **Card numbers and PINs** are always left for you to enter.
- **Safari**: rich text editors and drag-and-drop need Safari 26 or later.
- **Chrome and Edge extension 0.1.14** works more reliably on busy pages.

Vibe Work needs macOS 14 or later.

## 0.1.13 (2026-11-17)

Built for Vibe 3.1.2 on Python 3.14.8.

- **Approval cards** always show.
- **Mac dictation** hears you clearly.
- **Firefox page sharing** works with Ubuntu's Snap Firefox.
- **Saved PDFs** show only the page.
- **Pull request cards** work for branches from a fork.
- **Chrome and Edge extension 0.1.13**: record a page as a video, reopen a closed tab, date and colour fields, drag and hold.
- Security and smaller fixes.

## 0.1.12 (2026-11-17)

Built for Vibe 3.1.2 on Python 3.14.8.

- **Knowledge base**: name your folders, drives and Mistral libraries; the agent looks there first.
- **The agent saves keys and passwords to your vault** without the value entering the chat.
- **A clear frame** while the agent controls your browser, with **Pause** to take it over and hand it back.
- **Search your past prompts** with Ctrl+R in the composer.
- **Settings search** finds a setting by the words you already know.
- **Bring your setup** from Claude Code, Codex, OpenCode or Cursor.
- **Pull requests with their CI status**, requested changes and conflicts.
- **The agent can make its own copy** of a project to work in.
- **Plugin switches shared with Vibe**: turn a plugin off or on in Vibe or in Vibe Work.
- **Local network question**: the built-in browser asks before a public page reaches this computer or your network.
- **Firefox page sharing**: send a page to the chat with Ask Vibe Work.
- **Your Firefox** works with Ubuntu's Snap Firefox.
- **Vibe updates** offer only versions Vibe Work supports.
- Many smaller fixes.

## 0.1.11 (2026-11-13)

Built for Vibe 3.1.2 on Python 3.14.8.

- **Browser profiles** named as in Chrome and Edge, with a default profile to pick in Settings.
- **One-time codes**: the agent reads and enters them on web pages.
- **Protected fields in more languages**, including Latvian.
- **Custom connectors with sign-in** on Windows.

## 0.1.10 (2026-11-12)

Built for Vibe 3.1.2 on Python 3.14.8.

- **Your Firefox**: the agent works in Firefox. Set it up in Settings > Browser. On Linux it needs Mozilla's Firefox
  (the .deb package or the download), not the Snap package.
- **Your Safari**: forms, waiting for pages, finding page elements, page captures and full-page screenshots, copy and
  paste with images, and sharing a page from Safari's menu.
- **Browsers do more**: harder forms, waiting for pages, tables to a spreadsheet, page video and audio, copy and paste
  with images.
- **Checks while you build a page**: console, errors, network requests, element styles, phone and tablet sizes, light
  and dark.
- **Your Chrome and Your Edge**: each profile gets its own row; drag, tab groups and local files.
- **Hand over and take back**: for a CAPTCHA, payment or passkey, the agent hands you the tab and continues afterwards.
- **Chrome and Edge reconnect by themselves** after an update.
- **Built-in browser**: share a page to the chat; the agent types with real keyboard input.
- **Diagrams and math** are drawn in the chat.
- **Feedback from any screen** through the title bar icon.
- Clearer agent messages, safer browser work, less background activity, accessibility improvements and many smaller
  fixes.

## 0.1.9 (2026-11-09)

Built for Vibe 3.1.0 on Python 3.14.8.

- **Video review on Linux**: H.264, H.265, VP8, VP9 and AV1 videos, using the computer's installed media support, as on
  Windows and macOS. The agent finds Vibe Work's own video preview without being pointed to it.
- **Built-in browser**: the agent opens, focuses and closes its own windows; reads and answers page dialogs; signs in to
  HTTP Basic pages with an approved vault login; uses double, right and middle click and modifier keys; downloads files
  into the chat folder; captures one element or an area; and works with the site's cookies and storage.
- **Ask mode in the browser**: reading, searching, browsing, closing tabs, choosing options and ordinary downloads run
  without a prompt in every browser; entering or sending information asks first. A site's cookie and storage values,
  clipboard text, captured response bodies and raw request data need Full access.
- **Your Safari**: Back and Forward, screenshots, find on the page; and Vibe Work restores its Safari extension when it
  starts.
- **Vault**: choose whether it opens with your computer sign-in or asks for the vault password each time.
- **Faster on Windows**: tool calls start faster, with less background activity, and the optional click marker shows
  where the agent clicks.
- Removing Chrome or Edge disconnects only that browser; refusals name the check that stopped them; approval cards say
  exactly which permission an account sign-in grants, including full mail deletion and organization access.
- Many smaller fixes.

## 0.1.8 (2026-11-08)

Built for Vibe 3.1.0 on Python 3.14.8.

- **Your Safari** on macOS: the agent can work in your own Safari, as in Your Chrome. Set it up in Settings > Browser >
  Your Safari.
- **Send feedback**: report a bug or a suggestion in one short form from Settings > About, the tray menu or `/feedback`,
  with an optional screenshot.
- **Monthly plan usage**: see your plan allowance and remaining budget when Mistral reports them.
- **Context breakdown**: see how the last model call used the context window.
- **Your Chrome and Your Edge** open when the agent needs them, in a window of its own for each chat, and you turn each
  on or off separately.
- The agent can close the tabs it works with, and approval cards name the button or link it wants to click.
- **Local servers**: in the built-in browser and Your Safari, the agent can open your local development servers and
  pages on your home network.
- **Debug API**: outside tools now use a token; copy it in Settings > Developer.
- Faster contact sheets from 4K videos, and many smaller fixes.

## 0.1.7 (2026-11-06)

Built for Vibe 3.1.0 on Python 3.14.8.

- **Video review**: the agent can look at a local video on Windows and macOS, 4K included: evenly spaced frames,
  frames at chosen times, scene changes and contact sheets, shown in the chat.
- **Needs you**: a badge on the app icon or a mark in the tray shows when a chat is waiting for you. On Windows, a
  notification opens its chat from Notification Center too.
- **Built-in browser**: the agent can fill sliders, colour, date and suggestion fields. On cookie and subscription
  walls it sees the choices and prices, so it can discuss them with you.
- **Accept edits** asks less: ordinary reads and built-in browser actions run without a confirmation, as in Your
  Chrome.
- **Your Chrome and Your Edge**: in Ask, reading your history and bookmarks asks first, and each browser's readiness
  shows beside Add a browser tab.
- **When something goes wrong**: a rendering error offers Try again and Reload window, and a startup error says why.
- **Windows uninstall** can also remove installed Vibe runtimes and Vibe Work's saved credentials.
- **Project skills**: skills that a project pins in `.vibe/skills.toml` are installed from Mistral's skill registry
  when a chat starts in that folder.
- Faster with many or long chats, and many smaller fixes.

## 0.1.6 (2026-11-04)

Built for Vibe 3.0.4 on Python 3.14.8.

- **Your Edge**: the agent can work in your own Microsoft Edge, as in Your Chrome. Set it up in Settings > Browser > Your Edge.
- **Connect Chrome in one click**: setup shows one step at a time, and the agent knows when the extension is missing,
  off, not paired or out of date and offers the card to fix it.
- **Keeps working in the tray**: close the window and chats keep working (menu bar on macOS); a notification reopens
  the chat that needs you.
- **Temporary chats** start as soon as you send, without choosing a folder.
- **Company networks**: HTTP, HTTPS and SOCKS proxies with sign-in, addresses that skip them, and company certificates
  in Settings > Network.
- **Your Chrome does more** with extension 0.1.4: copy and paste, phone or tablet size, dark mode, test data for a
  page's requests and waiting for a download. A refused action says what to change.
- **Accept edits** no longer asks before the agent looks at the preview, reads its console or searches your folders.
- The Browser's ad and tracker blocker now works on Windows and macOS too.
- macOS now needs macOS 14 Sonoma or later.
- Many smaller fixes.

## 0.1.5 (2026-11-02)

Built for Vibe 3.0.4 on Python 3.14.8. This release adds accessibility settings, session costs and a browser that sees more of the page.

- Settings > Accessibility: text size from 100 to 200% (also Ctrl or Cmd with + and −), the system theme, contrast and
  motion. Contrast is better in both themes, and Windows contrast themes are followed.
- Screen readers find the chat's regions, speakers and messages, and hear when an answer is complete.
- Prompt sounds: a short sound when Vibe asks, and Vibe Work can read the question and its answers aloud. Prompts wait
  until you answer; Stop or closing the chat counts as No.
- Answer prompts by voice (off by default, inside your own voice chat): Vibe Work reads a new number for each prompt and
  you say "allow" with that number, or "no". Voice can allow local file actions only; a command can be declined by
  voice but not allowed.
- A prompt can no longer be answered by accident: a new one waits until you stop typing, and a held key does not
  answer it.
- Questions and plans show every answer and its description at once, in a compact list: pick one with a click or its
  number key, and select the words to copy them without answering.
- Every button on prompt, question and plan cards and in confirmation windows works with screen readers (VoiceOver
  on macOS, Narrator on Windows, Orca on Linux) and with Voice Control on macOS: say "Click" and an answer's number.
- Usage and plan shows the chat's cost, steps, cached tokens and tool calls, also for each subagent.
- When a task needs a connector you have not set up, the agent can point you to it; you connect it yourself.
- The Browser: the agent reads and uses controls inside embedded frames, such as sign-in boxes, like the rest of the
  page, and can click canvas and image controls it found on the page and controls that only accept a real mouse
  click, on Windows, macOS and Linux. On macOS a short ring shows
  where it clicked, and heavy news pages read correctly.
- In the Browser the agent can drag and drop, and press key combinations such as Ctrl+A or Shift+Tab.
- When a page asks for a file, the agent can attach files from the chat's folders. A page never opens a file picker
  or goes full screen from the agent's clicks; your own clicks work as before.
- Linux: an ad and tracker blocker in the Browser (Off, Balanced, Strict), and links work in pages saved as PDF.
- Vibe's warnings during a turn appear in the chat, and Settings say why Vibe refused a change.
- Restarting a server waits for its port, and a restart after an update is quick when the vault is locked.
- The chat keeps its place after Settings, and a subagent's notification opens its parent chat.
- If the vault you used last is gone, Vibe Work shows the vault chooser.
- Works with Mistral Vibe 3.0.4.
- Many smaller fixes.

## 0.1.4 (2026-10-31)

Built for Vibe 3.0.4 on Python 3.14.8. This release adds Your Chrome, a search tool for the agent and a current web engine on Linux.

- Your Chrome: when you ask for it, the agent works in your own Chrome, where you are already signed in, through the
  Vibe Work extension (Settings > Browser > Your Chrome > Set up). Each chat gets its own Chrome window and can use
  your open tabs; its access mode decides what the agent may do, a window one chat is working in stays its own, and
  Stop ends Chrome for the rest of that turn. Vault logins you allowed for a site sign in there too, without the
  agent seeing the password. The Vibe Work extension is in review at the Chrome Web Store: until Google publishes it,
  Your Chrome says it is waiting for that review, and the extension can be added once it is published.
- Local-network pages are off for the agent in Chrome; Settings > Developer > Local network pages for the agent in
  Chrome turns them on.
- The agent can search text and file names in the chat's folders, respecting ignored files.
- Recall earlier prompts with Up and Down in an empty message box, shared with the Vibe CLI.
- When the agent starts a Git repository or commits and Git has no name and email for you, Vibe Work asks you once
  and saves them in Git's settings (a value you already have is kept).
- The Processes dialog lists servers you start in a chat's Terminal tab, with their ports and Stop.
- While Vibe retries a model request, the chat shows the attempt and the reason.
- Changes names each subagent that edited a file.
- Linux: the .deb and the AppImage bring their own, current web engine instead of the system's, which Ubuntu no longer
  updates. Supported: Ubuntu 24.04 and 26.04, Debian 13; Debian 12 is not supported.
- Large 4 summarises a long chat later, at 800,000 tokens instead of 256,000; a compaction point you set yourself
  is kept.
- Works with Mistral Vibe 3.0.4.
- Many smaller fixes.

## 0.1.3 (2026-10-30)

Built for Vibe 3.0.3 on Python 3.14.8. This release adds @-mentions, edit previews with line numbers and connectors that need no sign-in.

- @-mentions: type @ in the message box to mention a file or another session in the same folder. Files are found by
  fuzzy name match; a session adds a chip with its title, first message and last answer.
- Edit previews: edit and write cards show the change with old and new line numbers and its +/− counts. Show the
  whole change shows all of it.
- When your default model is no longer offered, Vibe Work asks at launch: choose one of the models Vibe offers, or
  Later.
- Settings > Models and agent > Compaction point: choose for each model when a chat's history is compacted, or keep
  Default.
- Tools > Connectors: a connector that needs no sign-in shows Connect. One click connects it, and the next message
  can use its tools.
- Tools > Skills shows when each skill you added last changed.
- Vibe's configuration problems appear in the bell, one line each, with the file or folder first where there is one.
- Saying No in one of Vibe Work’s own prompts (Git guard, processes, vault, documents, protected folders, cards for
  Vibe Work’s tools) answers only that call and the turn goes on. A No on a card for Vibe’s own tools (commands,
  file edits) still stops the turn.
- Many smaller fixes.

## 0.1.2 (2026-10-29)

Built for Vibe 3.0.3 on Python 3.14.8. This release adds files and history, editors side by side and clearer permissions.

- Files tab: browse your project's folders, search file names and text, and open a result at its line. History shows
  who saved each version, when, what changed and what has not been published. The Git tab's actions are here too.
- Work before the first message: choose a folder on New chat and use Files, the editors, Terminal, Browser and
  Changes. Send your first message when you want Vibe to join you; what you opened stays open.
- Editors: each file has its own tab; Open to the side puts two files beside each other. Compare with saved version
  shows the saved text beside your edits. Settings > Appearance > Open files in also offers One File tab.
- Edit together: Vibe can read this chat's open files and selection. Its changes appear with marked lines; edits on
  different lines merge with yours, and changes to the same lines offer Keep yours, Take Vibe's or Compare side by side.
  Settings > General > Save open files before Vibe works is on by default.
- File previews: HTML and Markdown open as a preview, with Edit and Preview to the side; pictures and PDFs open as
  previews. Choose how HTML and Markdown open in Settings > Appearance.
- Saying No on any approval, including a subagent’s, stops the whole turn. Approvals wait until you answer.
- Permission prompts hold the current call until you answer; Allow runs it once in the same turn.
- Permission cards: commands, edits, questions and changes to Vibe's settings use the same card.
  Allow once covers one action; Allow for this session covers the actions the card describes. The session header
  lists those permissions with Revoke. Review lasting choices in Settings > Allowed without asking.
- Ctrl/Cmd+Shift+A goes to the open chat's waiting prompt, or to the oldest one in another chat when the open chat
  has none; answering returns focus to the message box. A prompt that opens in its own window comes to the front
  when you open its chat, click the chat's waiting status, choose Open session in the bell or press the shortcut;
  with several waiting in one chat, each press shows the next one.
- Prompt windows for a chat's Git, vault and saved-login requests keep the rest of the app usable: you can work in
  other chats while one waits. The chat that asked waits until you answer.
- After a restart, only turns that did not finish are marked Interrupted.
- A new message, /clear, /rewind or Undo turn right after a reply ends no longer fails on a busy computer.
- Windows: Stop also ends programs that Vibe's Git Bash commands started, including ones left in the background.
  A program started in the background inside one command now ends with that command, as on macOS and Linux;
  servers that should keep running are started through Vibe Work's process list.
- Layout: the chat list, the chat and one side tab show side by side. When the window is too narrow for all three,
  the list folds; opening it by hand then folds the side tab. Maximizing a side tab folds the list and the chat to
  strips that bring them back with one click.
- Settings > Instructions edits your AGENTS.md file: Save writes it at once. Add my terminal's AGENTS.md adds that
  file's text below yours.
- Tools > Marketplace: plugins on this computer show one line with what they contain; click it for the list.
- macOS: Browser and App preview pages stay below their toolbar, so the address bar and menus take clicks.
- F5 and Ctrl/Cmd+R reload the page shown in the Browser tab instead of the app window; in the Terminal tab they
  go to the terminal. If the app window reloads anyway, its pages wait in their tabs instead of staying on screen.
- Permission cards reveal focused controls in small windows; docked notifications keep Dismiss visible.
  Native confirmations show chat names as typed.
- Skip cancels a question without counting as No.
- Rate limit this minute follows the active key and updates from its model responses.
- Delete removes the chat. Copies left on disk appear in the orphan copies list with Throw away.
- The chat list stays available when one chat’s parent cannot be read.
- Document read failures name the missing file, unsupported document or folder boundary, or a folder given
  instead of a file.
- Stop ends a chat's subagent work and waiting permission cards, including after the parent finishes its turn.
  Subagent chats open quietly and stay readable. All child cards appear in
  the parent chat and Needs you. The bell follows waiting cards, a subagent's included; internal tool
  receipts stay out of the conversation.
- Secret commands follow each secret’s current permission: allowed secrets run without asking; otherwise choose
  Deny, Allow once or Always in a short window with the secret names, program, folder and chat. Always allows
  the requested secrets for this project. User only secrets stay hidden
  from the agent. Changes in Settings > Project secrets apply immediately to open chats.
- Secret command status remembers already reported outcomes. Permission decisions stay in Settings history.
- Identical pending Git commands share one permission sheet.
- Access-mode changes stay responsive while Vibe refreshes its configuration.
- Loops stay with the chat that created them when you use /new; that chat's loops pause until it is reopened.
  Deleting a loop updates that chat's loop label and leaves other chats' loops alone.
- Provider errors offer a plain explanation and details with stored secrets removed.
- Secret commands on Windows use the agent shell’s tool folders.
- Thinking Off turns off the reasoning response on supported Mistral models. The picker offers the levels the
  model takes; a level kept from earlier settings that the model does not take is sent as the nearest one it takes.
- Vibe 3: clearer file-search results, exact edit previews, compaction progress and the selected model's context
  limit. Vibe can wait for permission answers and secret commands, then continue when they are ready.
- Stop during compaction: the composer now says that Vibe finishes compacting in the background and that your next
  message is sent after that. Tools shows a connector that needs no sign-in as Not connected, with the reason.
- Model and thinking choices stay with each chat when you reopen it. New chats use the default in Settings.
  If a chat's chosen model is unavailable or Vibe would run a different model, it falls back to the Settings
  default with one alert naming both. The old choice is dropped and the chat stays open and sendable.
  If an agent or administrator pins another model, or the Settings default is unavailable too, the alert says
  which model Vibe runs. Each chat's model menu follows that chat's available models.
  Model menus and model-change dividers use Vibe's display names and catalog aliases.
- Plan on a page remains Vibe Work's planning mode. Chats saved in Plan first reopen in Ask with an explanation.
- Settings > Network tests company certificates with Vibe's Python connection rules too. Tools explains when a
  shared-only key or managed settings limits the available connections.
- Session logs: a secret found in a chat saved by Vibe 3 is shown with Open chat; deleting that chat removes it.
  Chats saved before the update still offer Redact. The Redact found secrets automatically switch is gone: nothing
  is changed in a saved chat until you press Redact.
- Settings > Models and agent no longer shows the Sampling (top p) and Longest answer rows.
- Branched chats can be deleted with the usual confirmation. If Vibe refuses to delete an orphaned subagent
  chat, its error is shown and the chat stays saved. The list names branched and subagent chats separately.
  Security distinguishes a recorded No, an unanswered prompt and an answer from the Debug API.
- The CLI sharing switch changes without a confirmation dialog. Its help explains the two chat lists;
  chats in the other list stay hidden until you switch back. Their copies stay with them; opening a remembered
  chat shows a plain notice.
- Saved instructions reach an open chat’s next turn once current work finishes, with the conversation kept.
  Project instructions show folder trust and offer Trust this folder before starting a new chat. The editor
  keeps its notice up to date when folder trust changes.
- Chat deletion finishes removing saved files, and retries unfinished removal the next time Vibe Work starts.
- Vibe checks HTTPS certificates with your system's certificate store, so it follows the trust decisions of your
  operating system and accepts company certificate authorities installed there.
- Updating from 0.1.1 installs Python 3.14 and Vibe 3.0.3 on first start. Vibe 3.0.3 reads older sessions; Vibe 2.26.1
  and earlier Vibe 3.0 releases cannot read sessions saved by Vibe 3.0.3, including sessions shared with your own
  command-line installation.
- Confirmation windows support the keyboard and desktop accessibility controls, with Cancel, Don't allow or Keep
  selected first.
- Changes to Vibe's settings, skills and agent profiles can be proposed for your review: the card shows each file's
  changes before you allow them. The bell groups refusals and permission decisions, with links back to the chat.
- Debug API folder choices save the requested main folder. Click outcomes report refusals, and control and
  rectangle reads follow the visible page and focused field, including buttons revealed on hover.
- Right-click menus: files, folders, search results, saved versions, editor tabs and changed lines offer actions in
  the same order. Point Vibe at this also works on selected terminal output, web pages and handbook sections;
  select words in Vibe's answer to Quote in reply.
- Send to Vibe Work: turn on Right-click menus in Settings > General > Send to Vibe Work, then right-click a file
  or folder in your file manager. On macOS, selected text also has Services > Ask Vibe Work. Items go into the
  message box; nothing is sent until you press Send.
- Skills: Tools > Skills lets you browse, install, turn on, turn off and remove skills. Skill and Marketplace
  installs show their source, licence and what runs before your Install click; removing an MCP server asks first.
  When a Mistral key is needed, Skills links to Account settings.
- GitHub reads: Settings > General > Let Vibe read GitHub with your gh login lets Vibe read pull requests, issues
  and checks using a GitHub sign-in you already set up with the GitHub command-line app. The token stays outside
  the agent, and this connection refuses writes.
- Capture: the Browser tab's Capture menu can save a page as a PDF with links or one HTML file with its pictures
  and styles. Design captures include transition timing in tokens.json. Full-page pictures keep their detail when
  App preview is zoomed out on macOS and Linux.
- Documents are read automatically on attach, including before the first message in New chat. Word,
  PowerPoint, Excel, CSV and text are read locally; PDFs and document images use OCR. Extracted text goes
  with the message. Long excerpts report which pages or lines are included and where more text is available.
  Failed reads show a reason and Try again.
- Reading a document in the chat's folder needs no card in Full access or Accept edits. Ask offers Allow once
  or No; the card names the file and page count when known, and says when its pages go to Mistral OCR.
  Allow once attaches and reads that document.
- Windows: file tools accept Git Bash drive paths, and commands that name them (`/c/Users/...`) get the same folder
  protections as native Windows paths, also when written with forward slashes (`C:/Users/...`) or in another
  letter case.
- Plugins: Remove and Turn off also end a plugin's approval when Vibe Work's data folder is reached through a link
  or spelled in another case.
- Read aloud on request: ask Vibe to read its last reply aloud once, with Skip and Stop, using your Narration voice
  without switching on voice chat or automatic narration.
- Power: Settings > General > Power > Keep this computer awake while Vibe is working is on by default. The screen
  can still turn off and lock; automatic sleep resumes when every chat is finished or waiting for you.
- The vault keeps its last state: unlocked when Vibe Work quits, it opens unlocked at the next start and after an
  update; Lock keeps it locked until you unlock it. The key stays in this computer's credential store while the
  vault is unlocked. The Remember on this computer choice is gone.
- After updating from 0.1.1 or 0.1.0, a vault that had Remember on this computer on starts locked once: type its
  password one time to establish the state it will keep for future starts.
- Settings > Account > Lock the vault when Vibe Work quits (off by default) locks the vault at every quit and deletes
  the kept key. If you had turned Remember on this computer off, this switch starts on.
- Updates check the required macOS version, Windows build or Linux system library (glibc) before downloading. If
  your system is too old, Settings > Updates says what is needed. Copies installed from a .deb point to the download
  page. Updates also clean up old installer files and keep the Settings buttons in view. An update installs only
  when its signature names the version that was offered.
- Many smaller improvements: long pastes fold into a Pasted text chip you can open; chat and side-panel headers
  line up; handbook answers take one line until you choose Show answers; warnings stay in their corner; the Full
  access warning appears when you raise access; setup accepts a replacement for a rejected key with fewer steps;
  removing secrets from saved chats handles linked folders and Windows paths; Windows plugin setup waits for busy
  folders; Windows handles very long folder paths; deleting a chat also removes its subagent chats; Linux can start
  with a warning if its desktop accessibility service is unavailable; a message queued while the agent works comes
  back to the message box once, unsent and with its pictures and context, when you press Stop or the turn fails;
  a plugin you turn on reaches chats that used subagents; the Debug API reaches the Files tab and editor controls;
  folder protection messages start with the reason, then the folder; a chat that waits for your answer sends no
  Finished notification until you have answered; and the key test in setup and Settings confirms with a short "Key works."

## 0.1.1 (2026-10-17)

Built for Vibe 2.26.1. This release adds a code editor, a Git tab for the whole project and company-network settings.

- Code editor: open a file from the chat and edit it next to the conversation, with find, undo and Save
  (Ctrl/Cmd+S). If the agent changes the same file, your unsaved edits stay: Compare or Reload.
- Git tab: the project folder, its subfolders and every session copy in one view, each with its branch, changed files
  and next step (Commit, Publish branch, Bring into main).
- File names in Vibe's answers open the file, also from subfolders. Right-click one to open, edit, show it in its
  folder or copy its path.
- Version history for beginners: a folder without git offers "Turn on version history"; set your commit name and email
  in Settings > General or in the Commit dialog. Your global git settings stay as they are.
- Company networks: Settings > Network sets a proxy, the addresses that skip it and a company certificate, with a
  connection test.
- Session logs: an optional check (Settings > Project secrets > Session logs) finds your stored secrets in saved chats
  and offers to remove them.
- Plugins you put in Vibe Work's plugins folder yourself stay off until you turn them on. The Tools page lists every
  plugin Vibe finds, with Turn on, Turn off and Remove.
- Recurring prompts: Vibe's /loop in the / menu; the chat's loops are listed and can be removed.
- Handbook pages take your answers right in the page, and a page can re-sort itself from them.
- Plainer screens: approval cards ask "Allow this edit?" or "Allow this command?"; git buttons use plain words and say
  why they are disabled; long confirmations are shown part by part.
- Windows: chats run without console windows; helper programs run hidden.
- Many smaller improvements: the message box grows up to eight lines, subagents' edits and approvals show in the
  parent chat, starting Vibe Work again brings its open window forward, and more.

## 0.1.0 (2026-10-14)

First public release for Windows, macOS and Linux, built for Vibe 2.26.1.

- Setup: Vibe installed into the app's own folder after you confirm (or an existing install of a supported version
  used), the Mistral key stored in an encrypted vault, Vibe given a placeholder and the key added by a local proxy.
- Sessions: Vibe's own sessions (shared with the Vibe CLI by default), grouped in projects, with search, pinning,
  archive and delete. The new-chat composer starts a session with the first message; a saved project's sidebar row
  and menu can create a chat in that project immediately.
- Turns: streaming answers with their steps, approval cards with the diff or the exact command, questions, access
  modes and model choice, images and documents (with optional Mistral OCR) in the message. New chats show effective
  access, model and thinking choices before a selector opens. Accepted attachments keep their originals in the
  project's `attachments/` folder and give the agent a usable path; Stop also covers manual compaction. Vibe's
  commands in the `/` menu (among them `/plugins` and `/reload-plugins`); a session keeps its access mode when the
  app restarts.
- Changes: the session's diff since it started, keep and revert by hunk, comments on lines sent to the agent.
- A git worktree per session on request, with a Keep or Remove choice when the session ends. Copies are removed only
  when you choose Remove; the bell alerts you at 15 copies and every 10 more, with a Sessions action. A `.worktreeinclude` file
  copies git-ignored files such as `.env` into the new copy (regular files only; links are never followed).
- Git in the Changes tab: a branch bar with Commit (exact file list, drafted message, the repository's commit hooks),
  Push (your own git sign-in, after you confirm remote and branch), pull requests through `gh` or the forge's page,
  a PR card with checks and reviews, and "Bring into main" for a session's copy. The agent can make local commits,
  merges and pulls through Vibe's access-mode card. Branch rewrites outside its own copy branch ask separately;
  push, the GitHub CLI (`gh`) and Git credential commands are refused by the agent command guard; the agent reads
  GitHub through the GitHub connector. The ordinary agent environment strips
  inherited Git and forge sign-in channels; the user's buttons use the user's Git sign-in.
- Side panel: the app preview (per-session ports and browser storage), the project handbook in an isolated viewer,
  files the agent mentions, an integrated terminal.
- Browser tab: pinned App preview and independent, reorderable web tabs, with controls and menus over the page. The
  agent opens public pages, reads, fills forms and clicks as far as you ask while you watch, with Stop and an action
  log. If a page does not render for the agent, it tells you plainly; you can open it in the Browser tab. Vault logins
  need your permission for the site; the agent never sees the password. You type one-time codes and card numbers
  yourself, and page text is data, never instructions. It can list this
  session's web tabs and close tabs it opened. Closing your tab asks Close or Keep unless you allow Close tabs you
  opened in Settings › Browser. Notes on App preview reach the agent with a picture of the element.
- Projects overview, handbook pages with clickable prototypes and pages that ask for your input, and quick edits
  in the File tab.
- Search across sessions, messages and files; session export; temporary chats deleted when you quit.
- Tools: a marketplace of reviewed skill packs, MCP servers and plugins (pinned downloads) and connectors.
- Capture from a page (Browser tab menu and the agent's `browser_capture`): design system as DESIGN.md + tokens.json
  from the live page, structure with layout boxes, media, the whole page (Markdown, text, HTML without scripts,
  full-page PNG), everything at once, before / after shots with a difference picture; saved in the session folder.
- Project secrets in the vault, used by the agent's commands only after you allow it (the agent never sees a value),
  and storing a key from a web page into the vault. The Vault and Project secrets settings let you choose a permission
  project without an open chat and set each entry to Ask each time, Allowed or Never.
- Safety reminders that refuse dangerous commands (recursive deletes of home or system folders, disk tools,
  shutdown), each switchable in Settings; more of Vibe's own settings in Settings.
- Processes: a monitor that knows which session started which process and port; the agent's dev servers keep running
  until you stop them; deleting a session asks whether to stop them, and what keeps running is listed with Stop.
- Notifications: the bell keeps approvals and other items needing attention, with Clear all to dismiss its entries
  and active notices.
- Voice: dictation, and voice chat with spoken answers and turn end on a pause (Mistral's Voxtral).
- Libraries: documents uploaded to your Mistral account and asked across, on the Libraries page or by the agent in the
  chats you allow (all, or one project), with numbered sources that open the document's text (billed by Mistral on
  your API key).
- Images: the agent makes and edits images with Mistral's image generation, saved in the session folder and shown in
  the chat. Mistral bills per image; Vibe's tool card may ask according to the session's access mode, with no separate
  image cost dialog.
- Work skills: deep research (a cited report), meeting prep (a one-page brief) and data analysis (CSV or Excel to a
  handbook report with charts). Data analysis and deep research keep raw data, chart markup and web pages out of the
  conversation (short summaries and digests instead), which cuts their tokens by about half to three quarters.
- Handbook pages with inline charts: the page title is no longer taken from a chart's own title.
- Settings page, notifications, light and dark themes, updates from GitHub Releases (installed when you ask), and
  Vibe updates from a signed list of tested Vibe versions.
- Debug API: a local API that can use the app as you do (off in release builds until turned on in Settings).
