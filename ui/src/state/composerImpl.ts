/**
 * The composer's actions, loaded on first use (`composer.ts` holds the facade): send, steer,
 * queue, `!cmd`, stop, retry, the session controls (model, access mode, skills, `/` commands), rewind and
 * branch, and attaching images. Kept out of the main bundle (the main chunk was 528 kB).
 * Depends on: composerSend, composerSession, composerRewind, the image model, coreStore, composerStore,
 * shellStore, sessionActions, toastStore. Called by: `composer.ts` (dynamic import).
 * Invariants: the facade caches the user's, Debug API's and trusted button-click action sets; every command is the
 * window's. The Debug API set's commands belong to the UI-control action being served (its reply waits for them),
 * while `origin: "window"` keeps a native click out of it through lazy loading and a queued send even when an
 * unrelated Debug API read is pending; they share the per-session send order.
 */
import { fileBytes, imageFromBytes, isImage } from "../features/composer/model/images";
import { createRewindActions } from "./composerRewind";
import { createSendActions, type RetryAttempts } from "./composerSend";
import { createSessionControls } from "./composerSession";
import type { ComposerStore } from "./composerStore";
import type { CoreController } from "./coreStore";
import type { SessionActions } from "./sessionActions";
import type { Shell } from "./shellStore";
import type { Toasts } from "./toastStore";
import type { ComposerInitialization } from "./composerDefaults";

/**
 * A view of `core` for one facade: the Debug API facade's commands belong to the action being served (its reply
 * waits for them); the window facade's (`window`) never do. Both are the window's commands.
 */
function lowered(core: CoreController, origin: "debug-api" | "window"): CoreController {
  const view = Object.create(core) as CoreController & { run: CoreController["run"] };
  view.run = (command) => core.run(command, origin === "window" ? { origin } : undefined);
  return view;
}

/** Builds the actions. */
export function createComposerActions(deps: {
  core: CoreController;
  composer: ComposerStore;
  shell: Shell;
  toasts: Toasts;
  sessions: SessionActions | null;
  /** Explicit origins survive lazy loading and per-session send ordering. */
  origin: "ui" | "debug-api" | "window";
  chains: Map<string, Promise<unknown>>;
  retries: RetryAttempts;
  initialization: ComposerInitialization;
  /** Rechecked after lazy loading and queued sends; reads key metadata only. */
  keyGuard?: (() => string | null) | undefined;
  /** Opens the Tools page (`/mcp`, `/connectors`). */
  openTools?: (() => void) | undefined;
  /** True for a Temporary chat (its prompts are not added to the shared prompt history). */
  isTemporary?: ((sessionId: string) => boolean) | undefined;
}) {
  const { composer, shell, toasts, sessions, chains } = deps;
  // The origin is bound when the set is built, never read from a global at call time.
  const core: CoreController = deps.origin === "ui" ? deps.core : lowered(deps.core, deps.origin);
  const rewind = createRewindActions({ core, composer, shell, toasts });
  let send: ReturnType<typeof createSendActions> | null = null;
  const controls = createSessionControls({
    core,
    composer,
    shell,
    toasts,
    sessions,
    rewind,
    trustedAccessPick: deps.origin === "window",
    initialization: deps.initialization,
    openTools: deps.openTools,
    send: () => {
      if (send === null) throw new Error("composer send actions are not ready");
      return send;
    },
  });
  send = createSendActions({
    core,
    composer,
    toasts,
    origin: deps.origin,
    runCommand: (id, name, args) => controls.runCommand(id, name, args),
    chains,
    retries: deps.retries,
    keyGuard: deps.keyGuard,
    isTemporary: deps.isTemporary,
    beforeTurn: (id) => controls.prepareSession(id),
    // the channel is open after a turn went out, so the chips can name the real mode and model.
    afterTurn: (id) => {
      if (core.store.get().sessions[id]?.runtime === undefined) void controls.loadRuntime(id);
    },
  });
  return {
    ...send,
    ...controls,
    ...rewind,
    /** Attaches image files the user chose; refused ones are named in one toast. Returns the count added. */
    async attachFiles(sessionId: string, files: readonly File[]): Promise<number> {
      let added = 0;
      const refused: string[] = [];
      for (const file of files) {
        const already = (composer.store.get().images[sessionId] ?? []).length;
        const result = imageFromBytes(
          file.name,
          await fileBytes(file),
          composer.nextId("img"),
          already,
        );
        if (isImage(result)) {
          composer.addImage(
            sessionId,
            deps.origin === "debug-api" ? { ...result, by: "debug-api" } : result,
          );
          added += 1;
        } else {
          refused.push(`${result.name}: ${result.reason}`);
        }
      }
      if (refused.length > 0) {
        toasts.push({
          kind: "warn",
          bellKind: "failure",
          text: `Not attached: ${refused.join(" · ")}`,
        });
      }
      return added;
    },
  };
}

/** The loaded actions. */
export type ComposerActions = ReturnType<typeof createComposerActions>;
