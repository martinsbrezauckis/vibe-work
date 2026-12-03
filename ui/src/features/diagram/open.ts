/**
 * Opens a diagram in the larger view of a chat: keeps its source for that chat, offers the Diagram button, shows the
 * panel on that tab and, once the drawing area exists, moves focus to it. The chat does not move.
 * Depends on: AppContext, state/diagramStore, hooks/focusWhenMounted. Called by: OpenerProvider, diagramRoute.
 */
import { focusWhenMounted } from "../../hooks/focusWhenMounted";
import { diagramStore } from "../../state/diagramStore";
import type { App } from "../shell/AppContext";

/** The drawing may take its two seconds in the worker, so the focus wait is longer than the default half second. */
const FOCUS_FRAMES = 300;

/** Shows `source` in the Diagram tab of `sessionId`, replacing what that chat had open there. */
export function openDiagram(app: App, sessionId: string, source: string): void {
  diagramStore.open(sessionId, source);
  app.panelTabs.setHidden("diagram", false);
  app.shell.actions.openTab("diagram", sessionId);
  focusWhenMounted({
    find: () => document.querySelector<HTMLElement>('[data-testid="diagram.area"]'),
    frames: FOCUS_FRAMES,
    preventScroll: true,
  });
}
