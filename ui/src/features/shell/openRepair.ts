/**
 * The Show file button of a notice that names a file to repair (a toast, a row of the notifications panel). Today the one
 * target is the app's own Vibe config, which a config repair notice's sentence names.
 * Depends on: App (core client, toasts), the window command `openConfigFile`. Called by: Toasts, NotificationsPanel.
 * Invariants:
 * - The window names no file: the core's `repair` field says which one, and the command takes no path.
 * - Quick repeat presses share one successful dispatch. A failure shows the core's sentence and allows an immediate retry.
 */
import { type ConfigFileOpened, type CoreClient, toCallError } from "../../protocol/client/types";
import type { RepairTarget } from "../../protocol/core";
import type { App } from "./AppContext";

/** What shows each target: one window command per name, none of them takes a path. */
const OPEN: Record<RepairTarget, (client: CoreClient) => Promise<ConfigFileOpened>> = {
  appConfig: (client) => client.openConfigFile(),
};

const REPEAT_PRESS_MS = 1000;
const nextOpen = new WeakMap<object, number>();

/** Shows the file `target` stands for; with one request in flight and a short pause after success. */
export async function openRepairFile(app: App, target: RepairTarget): Promise<void> {
  const core = app.core;
  if (core === null || app.uiControl.serving() || performance.now() < (nextOpen.get(core) ?? 0))
    return;
  nextOpen.set(core, Infinity);
  try {
    await OPEN[target](core.client);
    nextOpen.set(core, performance.now() + REPEAT_PRESS_MS);
  } catch (thrown) {
    nextOpen.delete(core);
    app.toasts.push({ kind: "warn", bellKind: "failure", text: toCallError(thrown).error.message });
  }
}
