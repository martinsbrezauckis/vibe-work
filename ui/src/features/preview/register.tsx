/**
 * Plugs the Browser tab into the app: creates the preview and agent-browser controllers, registers
 * the tab body over the placeholder and the `ui/browser` route, and opens the tab when the agent starts using the
 * session's browser. Requests for another session are remembered in its panel.
 * Depends on: store.ts, browser.ts, capture.ts, browserRoutes.ts, PreviewTab, pages/point (`insertChip`), AppContext types.
 * Called by: main.tsx (after the placeholders), the UI test rig.
 * Invariants: without a core nothing is registered (the placeholder stays); the returned function undoes the
 * registrations, hides every preview and stops following events. Notes go to the composer as chips and pictures
 * only (data, never a command).
 */
import { createLazyComponent } from "../../components/LazyChunk";
import { insertChip } from "../pages/point";
import { panelOwner } from "../../state/shellState";
import type { App } from "../shell/AppContext";
import { createBrowser } from "./browser";
import { createCapture } from "./capture";
import { registerBrowserRoute } from "./browserRoutes";
import { createPreviews } from "./store";
import { reportPreviewVisibility } from "./visibility";
import { startTrayBrowserUse } from "./trayBrowserUse";
import { registerReloadKeys } from "./reloadKeys";

/** Browser tab body loaded on demand when the tab is rendered. */
export const LazyPreviewTab = createLazyComponent({
  label: "the browser tab",
  testIdPrefix: "preview.tab",
  load: async () => ({ default: (await import("./PreviewTab")).PreviewTab }),
});

/** Registers the Browser tab body and route on `app`; returns the function that removes them. */
export function registerPreviewTab(app: App): () => void {
  const core = app.core;
  if (core === null) return registerReloadKeys(app, null, null);
  const previews = createPreviews(core);
  let pictures = 0;
  const browser = createBrowser(
    core,
    {
      chip: (sessionId, chip, origin) => insertChip(app, sessionId, chip, origin).ok,
      picture: (sessionId, name, data, bytes, origin) => {
        pictures += 1;
        app.composer.addImage(sessionId, {
          id: `browser-note-${String(pictures)}`,
          name,
          mimeType: "image/png",
          data,
          bytes,
          ...(origin === "debug-api" ? { by: "debug-api" as const } : {}),
        });
      },
    },
    (sessionId) => {
      // The user sees it: the agent started using this session's browser.
      if (panelOwner(app.shell.store.get()) === sessionId) app.shell.actions.openTab("browser");
    },
  );
  const capture = createCapture(core);
  const removeReloadKeys = registerReloadKeys(app, previews, browser);
  const stopVisibility = reportPreviewVisibility(core, app, browser);
  const stopTrayUse = startTrayBrowserUse(app, browser);
  const removeBody = app.panelTabs.register("browser", () => (
    <LazyPreviewTab previews={previews} browser={browser} capture={capture} />
  ));
  const stopPreviewRequests = core.listen((event) => {
    if (event.type === "previewShowRequested") {
      // A previous web tab can still be selected. Finish selecting App preview
      // before revealing the panel, including when the tool did not ask for a width.
      void browser.switchTab(event.sessionId, event.sessionId, true).then(() => {
        app.shell.actions.openTab("browser", event.sessionId);
      });
    }
  });
  const removeRoute = registerBrowserRoute(app, browser, previews, capture);
  // The New chat screen's pages, counted for its status line: the App preview with an address and web tabs.
  const count = () => {
    const owner = app.shell.store.get().newChatOwner;
    if (owner === null) return;
    const webTabs = (browser.store.get().tabs[owner] ?? []).filter((t) => t.kind === "web");
    const web = webTabs.length;
    app.newChat?.reportAddresses(webTabs.flatMap((t) => (t.preview?.url ? [t.preview.url] : [])));
    const appPreview = previews.store.get().lists[owner]?.preview?.url ? 1 : 0;
    app.newChat?.report("pages", web + appPreview);
  };
  const stopCount = [
    browser.store.subscribe(count),
    previews.store.subscribe(count),
    app.shell.store.subscribe(count),
  ];
  return () => {
    removeReloadKeys();
    for (const stop of stopCount) stop();
    stopPreviewRequests();
    stopVisibility();
    stopTrayUse();
    removeRoute();
    removeBody();
    previews.layout(null);
    previews.stop();
    browser.dispose();
  };
}
