/**
 * Plugs the Diagram tab into the app: the tab body over the placeholder, the `ui/diagram` route, the tab button
 * hidden until a diagram was opened in the selected chat (the tab hide is for the whole window, so it is set again
 * whenever the selected chat or the opened diagrams change), and the removal of a deleted chat's opened diagram.
 * Depends on: DiagramTab (lazy), diagramRoute, state/diagramStore, AppContext. Called by: main.tsx, the UI test rig.
 * Invariants: without a core nothing is registered (the placeholder stays); the returned function undoes every
 * registration and offers the button again.
 */
import { createLazyComponent } from "../../components/LazyChunk";
import { diagramStore } from "../../state/diagramStore";
import type { App } from "../shell/AppContext";
import { registerDiagramRoute } from "./diagramRoute";

/** Diagram tab body loaded on demand when it opens. */
export const LazyDiagramTab = createLazyComponent({
  label: "the diagram tab",
  testIdPrefix: "diagram.tab",
  load: async () => ({ default: (await import("./DiagramTab")).DiagramTab }),
});

/** Registers the Diagram tab on `app`; returns the function that removes it. */
export function registerDiagramTab(app: App): () => void {
  const core = app.core;
  if (core === null) return () => undefined;
  app.panelTabs.setHidden("diagram", true);
  const sync = () => {
    const selected = app.shell.store.get().selected;
    app.panelTabs.setHidden(
      "diagram",
      selected === null || diagramStore.sourceOf(selected) === null,
    );
  };
  const removers = [
    app.panelTabs.register("diagram", () => <LazyDiagramTab />),
    registerDiagramRoute(app),
    app.shell.store.subscribe(sync),
    diagramStore.store.subscribe(sync),
    core.onSessionsGone((ids) => {
      diagramStore.drop(ids);
    }),
  ];
  sync();
  return () => {
    for (const remove of removers) remove();
    app.panelTabs.setHidden("diagram", false);
  };
}
