/**
 * The tray's view of the built-in browser: the chats whose agent is using the browser, so the tray can say so in its
 * tooltip and offer Pause and Stop while the window is hidden (minimized or closed to the tray). It is kept up to date
 * whether or not the window is shown: a document in a hidden window does not report that reliably on every system. The window keeps its own controls: a tray pick runs the same Pause and Stop the page's
 * agent line has, and only for a chat this list named.
 * Depends on: the browser store (agent activity), the core store (titles, running turns), the desktop client.
 * Called by: registerPreviewTab.
 */
import type { App } from "../shell/AppContext";
import type { TrayBrowserAction, TrayBrowserChat } from "../../protocol/client/types";
import { runningTurnId } from "../composer/model/session";
import { sessionTitle } from "../../state/sessionSummary";
import { frameState } from "./AgentFrame";
import type { Browser } from "./browser";

/** The chats to list: those whose turn runs with the agent working in the browser. */
export function chatsUsingBrowser(app: App, browser: Browser): TrayBrowserChat[] {
  const core = app.core;
  if (core === null) return [];
  const sessions = core.store.get().sessions;
  const chats: TrayBrowserChat[] = [];
  for (const [id, agent] of Object.entries(browser.store.get().states)) {
    const entry = sessions[id];
    if (entry === undefined) continue;
    const turn = runningTurnId(entry.state ?? null, entry.session) !== null;
    if (frameState(agent, turn, false) !== "working") continue;
    chats.push({ id, name: sessionTitle(entry.session) });
  }
  return chats.sort((a, b) => a.id.localeCompare(b.id));
}

/** Carries out a tray pick with the window's own controls. */
export function runTrayAction(
  app: App,
  listed: readonly TrayBrowserChat[],
  pick: TrayBrowserAction,
) {
  if (!listed.some((chat) => chat.id === pick.sessionId)) return Promise.resolve();
  if (pick.action === "stop") return Promise.resolve(app.composer.actions?.stop(pick.sessionId));
  return (
    app.core?.run({
      type: "pausedTools",
      request: { op: "pause", sessionId: pick.sessionId, place: "the Vibe Work browser" },
    }) ?? Promise.resolve()
  );
}

/** Sends the list once per change, serially, for the shell's lifetime. */
export function startTrayBrowserUse(app: App, browser: Browser): () => void {
  const core = app.core;
  const send = core?.client.desktop?.browserUse;
  if (core == null || send === undefined) return () => undefined;
  let listed: readonly TrayBrowserChat[] = [];
  let sent = "";
  let writes = Promise.resolve();
  const update = () => {
    const chats = chatsUsingBrowser(app, browser);
    const key = JSON.stringify(chats);
    if (key === sent) return;
    sent = key;
    listed = chats;
    writes = writes
      .then(() =>
        send(chats, (pick) => void runTrayAction(app, listed, pick).catch(() => undefined)),
      )
      .catch(() => {
        sent = "";
      });
  };
  const stops = [core.store.subscribe(update), browser.store.subscribe(update)];
  update();
  return () => {
    for (const stop of stops) stop();
  };
}
