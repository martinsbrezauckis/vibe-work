/**
 * The Show file button of a notice that names a file to repair (a toast, a row of the notifications panel). Today the one
 * target is the app's own Vibe config, which a config repair notice's sentence names.
 * Depends on: App (core client, toasts), the window command `openConfigFile`. Called by: Toasts, NotificationsPanel.
 * Invariants:
 * - The window names no file: the core's `repair` field says which one, and the command takes no path.
 * - A second press while the file manager is being dispatched does nothing. A failure shows the core's sentence.
 */
import { type ConfigFileOpened, type CoreClient, toCallError } from "../../protocol/client/types";
import type { RepairTarget } from "../../protocol/core";
import type { App } from "./AppContext";

/** What shows each target: one window command per name, none of them takes a path. */
const OPEN: Record<RepairTarget, (client: CoreClient) => Promise<ConfigFileOpened>> = {
  appConfig: (client) => client.openConfigFile(),
};

const opening = new WeakSet<object>();

/** Shows the file `target` stands for; one request at a time per app. */
export async function openRepairFile(app: App, target: RepairTarget): Promise<void> {
  const core = app.core;
  if (core === null || app.uiControl.serving() || opening.has(core)) return;
  opening.add(core);
  try {
    await OPEN[target](core.client);
  } catch (thrown) {
    app.toasts.push({ kind: "warn", bellKind: "failure", text: toCallError(thrown).error.message });
  } finally {
    opening.delete(core);
  }
}
