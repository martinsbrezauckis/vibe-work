/**
 * The composer's session controls: the runtime snapshot behind the pickers, the model and
 * thinking pickers (`config/model/write`, pinned per session), the access menu
 * (`session/approvalPolicy/update`; native picks are consent, other Full access switches ask), the skills of the `/`
 * menu (`skills/list`), and the GUI `/` commands.
 * Depends on: coreStore, composerStore, composerSend, composerRewind, shellStore, sessionActions,
 * toastStore, the composer model. Called by: createComposer.
 * Invariants:
 * - Every call goes through the core and the gate; nothing is shown as switched before Vibe answered
 *   (the runtime in the reply, or the next `runtimeUpdated`, is what the chips show).
 * - Chips are initialized when a composer opens and before its first turn; menus never initialize picks.
 */
import { writeClipboard } from "./clipboard";
import { retryPluginRefresh } from "./composerPluginRecovery";
import { TEXT } from "../vocabulary";
import { PLUGIN_RELOAD_REFUSED } from "./composerStore";
import type { CoreError, JsonValue } from "../protocol/core";
import { formatTokens } from "./account";
import { toCallError } from "../protocol/client/types";
import { currentModeId, modeOf } from "../features/composer/model/access";
import {
  currentPick,
  selectedModel,
  unresolvedDefaultAlias,
  type CurrentPick,
} from "../features/composer/model/models";
import { anchorProblem } from "../features/composer/model/session";
import { type Obj, arr, obj, str } from "../features/transcript/model/entries";
import type { ComposerStore } from "./composerStore";
import { createLoopActions } from "./composerLoops";
import type { SendActions, SendOutcome } from "./composerSend";
import { handoffCleanupNotice, type RewindActions } from "./composerRewind";
import type { CoreController } from "./coreStore";
import type { SessionActions } from "./sessionActions";
import type { Shell } from "./shellStore";
import { repairOf } from "./notifications";
import { readFailedText } from "./readFailed";
import type { Toasts } from "./toastStore";
import {
  requireModelWriteAccepted,
  prepareComposerSession,
  type ComposerInitialization,
} from "./composerDefaults";

/** The runtime snapshot inside a reply (`{runtime: ...}`), if any. */
function runtimeIn(result: JsonValue | undefined): JsonValue | undefined {
  const runtime = obj(result ?? null)?.["runtime"];
  return obj(runtime ?? null) === null ? undefined : runtime;
}

/** The session controls. */
export function createSessionControls(deps: {
  core: CoreController;
  composer: ComposerStore;
  shell: Shell;
  toasts: Toasts;
  sessions: SessionActions | null;
  send: () => SendActions;
  rewind: RewindActions;
  /** Bound by the facade only for a trusted native access-menu event. */
  trustedAccessPick: boolean;
  initialization: ComposerInitialization;
  /** Opens the Tools page (connectors and MCP servers) like the rail's plug button; `/mcp`, `/connectors`. */
  openTools?: (() => void) | undefined;
}) {
  const { core, composer, shell, toasts, sessions, rewind } = deps;
  // Owned children are read through their parent; their views have no independent runtime or loops.
  const owned = (sessionId: string): boolean =>
    core.store.get().sessions[sessionId]?.ownedByParent === true;
  const call = async (method: string, params: Record<string, JsonValue>, token?: string) => {
    const reply = await core.run({
      type: "call",
      method,
      params,
      ...(token === undefined ? {} : { confirmationToken: token }),
    });
    if (reply.type !== "reply") throw new Error(`${method} did not return a usable reply.`);
    return reply.result;
  };
  const keepRuntime = (sessionId: string, result: JsonValue | null, accessSwitch = false) => {
    const runtime = runtimeIn(result ?? undefined);
    if (runtime !== undefined)
      core.setRuntime(
        sessionId,
        runtime,
        accessSwitch ? (currentModeId(runtime, undefined) ?? undefined) : undefined,
      );
  };
  const failed = (thrown: unknown): string => toCallError(thrown).error.message;
  const loops = createLoopActions({
    call: (method, params) => call(method, params),
    composer,
    toasts,
    mode: (sessionId) => {
      const entry = core.store.get().sessions[sessionId];
      const id = currentModeId(entry?.runtime, entry?.session, entry?.accessMode);
      return { id, label: modeOf(id)?.label ?? null };
    },
  });
  const followHandoff = async (
    source: string,
    result: JsonValue,
    followFromAnotherChat: boolean,
  ) => {
    const next = str(obj(obj(obj(result)?.["state"] ?? null)?.["session"] ?? null)?.["id"] ?? null);
    if (next === null || next.trim() === "" || next === source) return;
    const notice = handoffCleanupNotice(result);
    if (notice !== null) composer.note(next, notice);
    await core.run({ type: "refreshSession", sessionId: next });
    if (followFromAnotherChat || shell.store.get().selected === source)
      shell.actions.selectSession(next);
  };
  const compactionRuns = new Map<string, symbol>();
  // Counts the model writes per chat. A runtime read that began before a write (or while it was in flight) may carry the
  // model from before it; such an answer must not replace what the person picked.
  const modelWrites = new Map<string, number>();
  const noteModelWrite = (sessionId: string) => {
    modelWrites.set(sessionId, (modelWrites.get(sessionId) ?? 0) + 1);
  };
  const historyOf = (sessionId: string) =>
    arr(core.store.get().sessions[sessionId]?.state?.["history"]);

  const controls = {
    /** Loads effective chips and admits new-chat defaults before interaction or submission. */
    prepareSession(sessionId: string, fresh = false, held?: CurrentPick): Promise<boolean> {
      if (owned(sessionId)) return Promise.resolve(false);
      return prepareComposerSession(
        core,
        composer,
        deps.initialization,
        sessionId,
        fresh,
        held,
        (error) => {
          composer.note(sessionId, error.message);
          toasts.push({
            kind: "error",
            bellKind: "failure",
            text: error.message,
            ...repairOf(error),
          });
        },
      );
    },
    retryPluginRefresh: (sessionId: string): Promise<void> =>
      retryPluginRefresh(core, composer, sessionId),
    /** Reads an attached session's runtime; a detached chat keeps its saved composer values. */
    async loadRuntime(sessionId: string): Promise<boolean> {
      if (owned(sessionId)) return false;
      try {
        const writes = modelWrites.get(sessionId);
        const result = await call("runtime/read", { sessionId });
        // A pick started or finished meanwhile: its own reply holds the newer runtime, so this answer is dropped.
        if (modelWrites.get(sessionId) === writes) keepRuntime(sessionId, result);
        return true;
      } catch {
        return false;
      }
    },
    /**
     * Refreshes the configured models from the lobby so later saved choices apply to new chats. With `waitMs`, a
     * read that has not answered by then is no longer waited for (`false`): it carries on and its answer is kept
     * when it comes.
     */
    async loadConfig(waitMs?: number): Promise<boolean> {
      const read = async (): Promise<boolean> => {
        try {
          const cwd = shell.store.get().newFolder;
          const refresh = unresolvedDefaultAlias(composer.store.get().config ?? undefined) !== null;
          const result = await call("config/read", {
            ...(cwd === null ? {} : { cwd }),
            ...(refresh ? { refreshModelCatalog: true } : {}),
          });
          if (result === null) return false;
          composer.setConfig(result);
          return true;
        } catch {
          return false;
        }
      };
      if (waitMs === undefined) return read();
      let timer: ReturnType<typeof setTimeout> | undefined;
      const late = new Promise<boolean>((resolve) => {
        timer = setTimeout(() => {
          resolve(false);
        }, waitMs);
      });
      try {
        return await Promise.race([read(), late]);
      } finally {
        clearTimeout(timer);
      }
    },
    /**
     * Loads the skills the `/` menu offers (`skills/list`), once per session; `force` reads them again (the menu's Try
     * again). A failed read says so in the menu and keeps the skills already shown.
     */
    async loadSkills(sessionId: string, force = false): Promise<void> {
      if (!force && composer.store.get().skills[sessionId] !== undefined) return;
      try {
        const result = await call("skills/list", { sessionId });
        const { skillRows } = await import("../features/composer/model/slash");
        composer.setSkills(sessionId, skillRows(result ?? undefined));
        composer.setSkillsFailed(sessionId, null);
      } catch (thrown) {
        // No skills were read yet: an empty list ends the menu's load-once effect; the line says why it is empty.
        if (composer.store.get().skills[sessionId] === undefined) composer.setSkills(sessionId, []);
        composer.setSkillsFailed(sessionId, readFailedText("skills", thrown));
      }
    },
    /** Reads the session's loops (`loops/list`) for the Loops list and the session row's mark. */
    loadLoops: (sessionId: string, force = false) =>
      owned(sessionId) ? Promise.resolve() : loops.loadLoops(sessionId, force),
    runLoop: (
      sessionId: string,
      row: import("../features/composer/model/loops").LoopRow,
      running: boolean,
      turnId: string | null,
    ) => loops.runLoop(sessionId, row, running, turnId),
    updateLoop: (
      sessionId: string,
      row: import("../features/composer/model/loops").LoopRow,
      prompt: string,
      interval?: string,
    ) => loops.updateLoop(sessionId, row, prompt, interval),
    /** Deletes one loop of the session (`loops/delete`). */
    deleteLoop: (sessionId: string, loopId: string) => loops.deleteLoop(sessionId, loopId),
    /** Deletes every loop of the session (`loops/clear`). */
    clearLoops: (sessionId: string) => loops.clearLoops(sessionId),
    /** Pins a model and/or thinking level to the session (`config/model/write`). */
    async pickModel(
      sessionId: string,
      modelAlias?: string,
      reasoningEffort?: string,
    ): Promise<boolean> {
      composer.setMenu(null);
      noteModelWrite(sessionId);
      try {
        const selected = selectedModel(core.store.get().sessions[sessionId]?.runtime, modelAlias);
        const pending = deps.initialization.pending.get(sessionId);
        if (pending !== undefined) await pending;
        const reply = await core.run({
          type: "pickModel",
          sessionId,
          ...(modelAlias === undefined ? {} : { modelAlias }),
          ...selected,
          ...(reasoningEffort === undefined ? {} : { reasoningEffort }),
        });
        if (reply.type !== "reply") return false;
        requireModelWriteAccepted(reply.result);
        noteModelWrite(sessionId);
        keepRuntime(sessionId, reply.result);
        if (runtimeIn(reply.result) === undefined)
          if (!(await controls.loadRuntime(sessionId))) return false;
        const actual = currentPick(core.store.get().sessions[sessionId]?.runtime, undefined);
        if (
          obj(reply.result)?.["modelChoiceFallback"] !== true &&
          ((modelAlias !== undefined && actual.alias !== modelAlias) ||
            (reasoningEffort !== undefined && actual.effort !== reasoningEffort))
        )
          return false;
        deps.initialization.ready.add(sessionId);
        return true;
      } catch (thrown) {
        const error = toCallError(thrown).error;
        if (error.code !== "accessModeUnverified")
          toasts.push({
            kind: "error",
            bellKind: "failure",
            text: error.message,
            ...repairOf(error),
          });
        return false;
      }
    },
    /**
     * Switches the access mode. A native menu pick is the user's decision; other Full access switches
     * ask for a native token. The core still gates every call; declining leaves the mode unchanged.
     */
    async setAccess(sessionId: string, agentName: string): Promise<boolean> {
      composer.setMenu(null);
      try {
        const pending = deps.initialization.pending.get(sessionId);
        if (pending !== undefined) await pending;
        let token: string | undefined;
        if (modeOf(agentName)?.confirm === true && !deps.trustedAccessPick) {
          const answer = await core.run({
            type: "requestConfirmation",
            method: "session/approvalPolicy/update",
            params: { sessionId, approvalPolicy: agentName },
          });
          if (answer.type === "confirmation") token = answer.token;
        }
        const reply = await core.run({
          type: "setAccessMode",
          sessionId,
          agentName,
          ...(token === undefined ? {} : { confirmationToken: token }),
        });
        keepRuntime(sessionId, reply.type === "reply" ? reply.result : null, true);
        if (runtimeIn(reply.type === "reply" ? reply.result : undefined) === undefined) {
          await controls.loadRuntime(sessionId);
        }
        return true;
      } catch (thrown) {
        const error = toCallError(thrown).error;
        if (error.code !== "confirmationDeclined" && error.code !== "accessModeUnverified")
          toasts.push({
            kind: "error",
            bellKind: "failure",
            text: error.message,
            ...repairOf(error),
          });
        return false;
      }
    },
    /** Runs a GUI `/` command (`slashNames.ts`); `args` is the text after the name. */
    async runCommand(sessionId: string, name: string, args: string): Promise<SendOutcome> {
      const done = (): SendOutcome => ({ ok: true, kind: "command" });
      const fail = (message: string, error?: CoreError): SendOutcome => {
        composer.note(sessionId, message);
        toasts.push({
          kind: "error",
          bellKind: "failure",
          text: message,
          ...(error === undefined ? {} : repairOf(error)),
        });
        return { ok: false, kind: "command", message };
      };
      const invalid = (message: string): SendOutcome => {
        composer.note(sessionId, message);
        return { ok: false, kind: "command", message };
      };
      const lastUser = (): Obj | null => {
        const users = historyOf(sessionId)
          .map(obj)
          .filter((e): e is Obj => e?.["role"] === "user" && e["type"] === "message");
        return users.length > 0 ? (users[users.length - 1] ?? null) : null;
      };
      try {
        switch (name) {
          case "feedback":
            await core.run({
              type: "feedback",
              request: {
                op: "open",
                draft: { kind: "bug", title: "", description: args, remarks: "" },
              },
            });
            return done();
          case "compact": {
            if (composer.store.get().compacting[sessionId] === true)
              return fail("Context compaction is already running.");
            const run = Symbol("compaction");
            compactionRuns.set(sessionId, run);
            composer.setCompacting(sessionId, true);
            try {
              const result = await call("session/compact", {
                sessionId,
                ...(args === "" ? {} : { extraInstructions: args }),
              });
              // A long compact can finish after the person has opened a different chat.
              await followHandoff(sessionId, result, false);
              return done();
            } catch (thrown) {
              const error = toCallError(thrown).error;
              if (error.code !== "cancelled" || error.serverCode !== "compactionStopped")
                throw thrown;
              // The stopped channel cannot report the background compaction completing.
              composer.note(sessionId, null);
              return done();
            } finally {
              if (compactionRuns.get(sessionId) === run) {
                compactionRuns.delete(sessionId);
                composer.setCompacting(sessionId, false);
              }
            }
          }
          case "new":
          case "clear": {
            const result = await call("session/history/clear", { sessionId });
            await followHandoff(sessionId, result, true);
            return done();
          }
          case "rename":
            if (args === "") return invalid("Type the new name after /rename.");
            await sessions?.rename(sessionId, args);
            return done();
          case "rewind":
          case "branch": {
            const user = lastUser();
            const problem =
              user === null ? "There is no message to go back to." : anchorProblem(user);
            if (user === null || problem !== null) return invalid(problem ?? "Nothing to rewind.");
            const id = str(user["id"] ?? null) ?? "";
            if (name === "branch") {
              await rewind.branch(sessionId, id);
            } else {
              const text = arr(user["content"])
                .map((b) => str(obj(b)?.["text"] ?? null) ?? "")
                .join("");
              await rewind.openRewind(sessionId, id, text);
            }
            return done();
          }
          case "retry":
            return await deps.send().retry(sessionId, args);
          case "model":
          case "thinking":
            composer.setMenu({ sessionId, kind: "model" });
            return done();
          case "reload": {
            const refreshed = await core.run({ type: "refreshPlugins", sessionId });
            if (refreshed.type === "reply" && obj(refreshed.result)?.["pending"] !== true)
              composer.pluginReloaded(sessionId);
            composer.note(
              sessionId,
              refreshed.type === "reply" && obj(refreshed.result)?.["pending"] === true
                ? "Plugins will refresh when this reply ends."
                : "Config, skills and plugins refreshed.",
            );
            return done();
          }
          case "status": {
            const result = await call("runtime/read", { sessionId });
            keepRuntime(sessionId, result);
            const runtime = obj(obj(result)?.["runtime"] ?? null);
            const model = str(
              obj(obj(runtime?.["config"] ?? null)?.["activeModel"] ?? null)?.["displayName"] ??
                null,
            );
            const agent = currentModeId(runtime ?? undefined, undefined);
            const window = runtime?.["contextWindow"];
            const tokens = obj(core.store.get().sessions[sessionId]?.session["tokenUsage"] ?? null);
            const total = tokens?.["totalTokens"];
            composer.note(
              sessionId,
              [
                `Model: ${model ?? "unknown"}`,
                `access: ${modeOf(agent)?.label ?? "unknown"}`,
                typeof window === "number" ? `compacts at ${formatTokens(window)} tokens` : null,
                typeof total === "number" ? `used so far: ${String(total)} tokens` : null,
              ]
                .filter((x) => x !== null)
                .join(" · "),
            );
            return done();
          }
          case "log": {
            const result = await call("session/log/read", { sessionId });
            const path = str(obj(obj(result)?.["log"] ?? null)?.["path"] ?? null);
            composer.note(
              sessionId,
              path === null ? `${TEXT.thisSession} has no log file.` : `Log: ${path}`,
            );
            return done();
          }
          case "copy": {
            const answers = historyOf(sessionId)
              .map(obj)
              .filter((e): e is Obj => e?.["role"] === "assistant");
            const last = answers[answers.length - 1];
            const text = arr(last?.["content"])
              .map((b) => str(obj(b)?.["text"] ?? null) ?? "")
              .join("");
            if (text === "") return invalid("There is no answer to copy yet.");
            await writeClipboard(text);
            return done();
          }
          case "help":
            shell.actions.setOverlay("palette");
            return done();
          case "plugins": {
            const catalog = await call("plugin_catalog/read", { sessionId });
            const groups = arr(obj(obj(catalog)?.["plugins"] ?? null)?.["plugins"])
              .map(obj)
              .map(
                (plugin) =>
                  [
                    str(plugin?.["name"] ?? null) ?? "plugin",
                    arr(plugin?.["components"]).length,
                  ] as const,
              );
            composer.note(
              sessionId,
              groups.length === 0
                ? `${TEXT.thisSession} runs no plugins.`
                : `Plugins in this chat: ${groups.map(([name, n]) => `${name} (${String(n)})`).join(", ")}.`,
            );
            return done();
          }
          case "reload-plugins": {
            // Vibe answers `{}`; the change is read from the session's components before and after (like the CLI).
            const before = pluginComponents(await call("plugin/info", { sessionId }));
            try {
              const refreshed = await core.run({ type: "refreshPlugins", sessionId });
              if (refreshed.type === "reply" && obj(refreshed.result)?.["pending"] === true) {
                composer.note(sessionId, "Plugins will refresh when this reply ends.");
                return done();
              }
            } catch (thrown) {
              const rejected = toCallError(thrown).error.serverCode === "pluginReloadRejected";
              console.warn("Plugin refresh failed:", failed(thrown));
              const message = rejected
                ? PLUGIN_RELOAD_REFUSED
                : "This chat could not finish refreshing its plugins; send a message to try again.";
              composer.pluginReloadRefused(sessionId, message);
              return { ok: false, kind: "command", message };
            }
            composer.pluginReloaded(sessionId);
            const after = pluginComponents(await call("plugin/info", { sessionId }));
            const added = after.filter((name) => !before.includes(name));
            const removed = before.filter((name) => !after.includes(name));
            composer.note(
              sessionId,
              added.length === 0 && removed.length === 0
                ? "Plugins reloaded. Nothing changed."
                : [
                    "Plugins reloaded.",
                    added.length > 0 ? `Added: ${added.join(", ")}.` : null,
                    removed.length > 0 ? `Removed: ${removed.join(", ")}.` : null,
                  ]
                    .filter((x) => x !== null)
                    .join(" "),
            );
            return done();
          }
          case "loop":
            return await loops.runLoopCommand(sessionId, args);
          case "config":
            shell.actions.openSettings();
            return done();
          case "data-retention":
            shell.actions.openSettings("about", "data-retention");
            return done();
          case "mcp":
          case "connectors":
            if (deps.openTools === undefined) return invalid("Tools are not available here.");
            deps.openTools();
            return done();
          case "resume":
          case "continue":
            shell.actions.closeSettings();
            shell.actions.showList();
            return done();
          case "todo":
            shell.actions.openTab("plan");
            return done();
          default:
            return invalid(`/${name} is not a command.`);
        }
      } catch (thrown) {
        const error = toCallError(thrown).error;
        return error.code === "accessModeUnverified"
          ? invalid(error.message)
          : fail(error.message, error);
      }
    },
  };
  return controls;
}

/** The component names (`kind:name`) of a `plugin/info` reply, sorted. */
function pluginComponents(reply: JsonValue | null): string[] {
  return arr(obj(obj(reply)?.["info"] ?? null)?.["components"])
    .map(obj)
    .map((c) => {
      const name = str(c?.["name"] ?? null);
      return name === null ? null : `${str(c?.["kind"] ?? null) ?? "component"} ${name}`;
    })
    .filter((x): x is string => x !== null)
    .sort();
}
