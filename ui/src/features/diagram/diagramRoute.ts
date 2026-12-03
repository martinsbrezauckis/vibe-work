/**
 * The `ui/diagram` UI-control route (listed by the Rust host in `crates/vw-host/src/host_routes.rs`): the Diagram tab as a
 * person controls it, through the same code the buttons use; the window does the work.
 * - `state` (default): a PURE READ with no other field. It reads the shown source (this chat's opened diagram), whether the
 *   tab is shown, its status, the natural size, the zoom in percent, whether Fit is on, the sentence on show and the last
 *   picture result. It never opens, focuses, scrolls or changes anything;
 * - `open {source}`: the Open larger button for a source whose drawn block is in the open chat's loaded rows (else
 *   `notFound`);
 * - `zoomIn`, `zoomOut`, `fit`, `fullSize`, `copySource`, `copyPicture`: the toolbar's buttons (`notFound` while the tab
 *   shows no drawn diagram);
 * - `savePicture {destination}`: Save picture to an absolute path the core allows only to the Debug API; without a
 *   destination it answers `invalidParams` and opens no dialog.
 * Depends on: live, open, diagramStore, routeInput. Called by: register.tsx.
 * Invariants: bodies are validated (`invalidParams` names the field); an action never runs while the tab is not shown.
 */
import { bodyObject, isStateRead, oneOf, settleWithin, textField } from "../../state/routeInput";
import { diagramStore } from "../../state/diagramStore";
import { computeLayout } from "../../state/panelLayout";
import { panelOf } from "../../state/shellState";
import { UiControlError } from "../../state/uiControl";
import type { App } from "../shell/AppContext";
import { type DiagramLive, currentLive } from "./live";
import { openDiagram } from "./open";

const ACTIONS = [
  "state",
  "open",
  "zoomIn",
  "zoomOut",
  "fit",
  "fullSize",
  "copySource",
  "copyPicture",
  "savePicture",
] as const;

/** The chat the window shows. */
function selectedChat(app: App): string {
  const id = app.shell.store.get().selected;
  if (id === null) throw new UiControlError("invalidParams", "no chat is selected");
  return id;
}

/** The active panel must actually be visible, not merely mounted behind a folded layout or covering page. */
function shown(app: App): boolean {
  const shell = app.shell.store.get();
  const panel = panelOf(shell);
  const width = window.innerWidth / (Number(document.documentElement.style.zoom) || 1);
  const element = document.querySelector<HTMLElement>('[data-testid="shell.side-panel"]');
  if (shell.settings.open || app.projects?.store.get().open) return false;
  return (
    panel.open &&
    panel.active === "diagram" &&
    computeLayout(shell, width).panelOpen &&
    element !== null &&
    element.closest('[aria-hidden="true"]') === null
  );
}

/** Only use a live handle belonging to the selected chat and the source it currently holds. */
function shownLive(app: App): DiagramLive | null {
  if (!shown(app)) return null;
  const id = app.shell.store.get().selected;
  const live = currentLive();
  return live !== null &&
    live.sessionId === id &&
    id !== null &&
    live.source === diagramStore.sourceOf(id)
    ? live
    : null;
}

/** What the route answers: this chat's opened diagram and what the mounted tab shows. Reads only. */
function state(app: App): Record<string, unknown> {
  const id = app.shell.store.get().selected;
  const live = shownLive(app);
  return {
    source: id === null ? null : diagramStore.sourceOf(id),
    shown: shown(app),
    ...(live?.read() ?? {
      status: null,
      natural: null,
      zoom: null,
      fit: null,
      message: null,
      problem: false,
      lastResult: null,
    }),
  };
}

/** The mounted tab, only while it shows a drawn diagram. */
function drawnTab(app: App): DiagramLive {
  const live = shownLive(app);
  const status = live?.read().status;
  if (live === null || status === "drawing" || status === "failed")
    throw new UiControlError("notFound", "the Diagram tab shows no drawn diagram");
  return live;
}

/** True when a drawn block with exactly this source is in the open chat's loaded rows. */
function hasDrawnBlock(source: string): boolean {
  return [...document.querySelectorAll<HTMLElement>('.tx .md-diagram [role="img"]')].some(
    (block) => block.getAttribute("aria-label") === source,
  );
}

async function route(app: App, body: unknown): Promise<unknown> {
  const input = bodyObject(body);
  const action = input["action"] === undefined ? "state" : oneOf(input, "action", ACTIONS);
  if (action === "state") {
    if (Object.keys(input).some((key) => key !== "action"))
      throw new UiControlError("invalidParams", "state takes no other field");
    return state(app);
  }
  switch (action) {
    case "open": {
      const source = textField(input, "source");
      const id = selectedChat(app);
      if (!hasDrawnBlock(source))
        throw new UiControlError(
          "notFound",
          "no drawn diagram with that source is in the open chat",
        );
      openDiagram(app, id, source);
      await settleWithin(() => currentLive()?.read().status === "ready", 3000);
      break;
    }
    case "zoomIn":
      drawnTab(app).zoomIn();
      break;
    case "zoomOut":
      drawnTab(app).zoomOut();
      break;
    case "fit":
      drawnTab(app).fit();
      break;
    case "fullSize":
      drawnTab(app).fullSize();
      break;
    case "copySource": {
      const live = shownLive(app);
      if (live === null || live.read().status === "failed")
        throw new UiControlError("notFound", "the Diagram tab is not shown");
      await live.copySource();
      break;
    }
    case "copyPicture": {
      const result = await drawnTab(app).copyPicture();
      if (result === "busy")
        throw new UiControlError("denied", "A picture action is already in progress.");
      return { ...state(app), lastResult: result };
    }
    case "savePicture": {
      const destination = textField(input, "destination");
      const result = await drawnTab(app).savePicture(destination);
      if (result === "busy")
        throw new UiControlError("denied", "A picture action is already in progress.");
      return { ...state(app), lastResult: result };
    }
  }
  return state(app);
}

/** Registers `ui/diagram` on `app`; returns the function that removes it. */
export function registerDiagramRoute(app: App): () => void {
  return app.uiControl.register("diagram", (body) => route(app, body), isStateRead);
}
