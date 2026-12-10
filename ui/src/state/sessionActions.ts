/**
 * What the user can do to a session from the list: open, rename, pin, archive, delete (behind the
 * native confirmation), show its folder, start a session in a folder, trust a folder. Each action
 * sends typed commands through the core controller and folds the confirmed result into the model
 * (nothing is shown as done before Vibe says so).
 * Depends on: coreStore (`CoreController`), shellStore, toastStore, protocol types.
 * Called by: the list components, the palette, the UI-control `sessions` route.
 * Invariants:
 * - Delete never sends `session/delete` without a token from `requestConfirmation`, and the token
 *   exists only if the native dialog was approved; a declined dialog sends nothing and shows no toast.
 * - Opening a session marks it seen (`session/markAsSeen`) once, and only when Vibe reports it as
 *   unseen (`isUnseen`), so a read in the CLI is a read here too.
 * - The folder picker is native and owned by Rust; a path typed or sent by the webview never
 *   reaches the gate as "picked".
 * - Failures become one toast with the core's message; actions never throw to the caller.
 * - The core always knows which session the main view shows (`watchViewed`): it reads a detached
 *   session and keeps an already live channel open while it is shown.
 */
import type { Command, JsonValue, ProcessesResult } from "../protocol/core";
import { CoreCallError, toCallError } from "../protocol/client/types";
import { TEXT, wording } from "../vocabulary";
import { announce } from "./announcer";
import { currentModeId } from "../features/composer/model/access";
import { obj } from "../features/transcript/model/entries";
import type { CoreController } from "./coreStore";
import { sessionTitle, summarize } from "./sessionSummary";
import { repairOf } from "./notifications";
import { reportMissingChat } from "./sessionOpenError";
import { createStore } from "./createStore";
import type { Shell } from "./shellStore";
import type { Toasts } from "./toastStore";

/** A delete that Windows refused because one of the chat's files is still open somewhere. */
const FILE_IN_USE =
  "This chat could not be deleted because Windows still has one of its files open. Try again in a moment.";

/** Guidance shown when the user tries to trust a folder without picking it natively first. */
export const TRUST_PICK_GUIDANCE = "To trust this folder, pick it with “Choose folder…” first.";

/** Plain reason shown when a folder has no project config, skills or instructions to trust. */
export const NO_PROJECT_SETTINGS_TO_TRUST =
  "This folder has no project settings, skills or instructions to trust yet.";

/** Parsed answer from `workspace/trust/status`. */
export interface TrustStatus {
  status: string | null;
  files: string[];
  canTrust: boolean;
}

const strings = (value: JsonValue | undefined): string[] =>
  Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];

/** Extracts trust status, detected files and whether Vibe accepts a trust decision for the folder. */
export function parseTrustStatus(result: JsonValue | undefined): TrustStatus {
  const reply =
    typeof result === "object" && result !== null && !Array.isArray(result) ? result : null;
  const details = reply?.["details"];
  const detailObj =
    typeof details === "object" && details !== null && !Array.isArray(details) ? details : null;
  const detected = strings(detailObj?.["detectedFiles"]);
  const decisions = detailObj?.["availableDecisions"];
  return {
    status: typeof reply?.["status"] === "string" ? reply["status"] : null,
    files: detected.length > 0 ? detected : strings(detailObj?.["repoDetectedFiles"]),
    canTrust:
      details === undefined
        ? true
        : detailObj !== null && (!Array.isArray(decisions) || decisions.length > 0),
  };
}

/** The actions, bound to one app's stores. */
export function createSessionActions(deps: {
  core: CoreController;
  shell: Shell;
  toasts: Toasts;
  /**
   * Right after a delete: the question about processes the session left running (they
   * stop before its copy may be removed). Its answer goes back to the `ui/sessions` route.
   */
  afterDelete?: ((id: string) => Promise<ProcessesResult | null>) | undefined;
}) {
  const { core, shell, toasts } = deps;
  const seenInFlight = new Map<string, Promise<void>>();
  const keepUnread = new Set<string>();
  const markingUnread = new Set<string>();
  let selectionEpoch = 0;
  const trustGuidance = createStore<string | null>(null);
  // Ids whose last mark-as-seen failed: not retried by the watcher (no error loop), only by opening.
  const seenFailed = new Set<string>();

  const fail = (thrown: unknown, sessionId?: string): void => {
    const error = toCallError(thrown).error;
    if (error.code === "confirmationDeclined" || error.code === "accessModeUnverified") return;
    if (sessionId !== undefined && reportMissingChat(thrown, toasts, sessionId)) return;
    toasts.push({ kind: "error", bellKind: "failure", text: error.message, ...repairOf(error) });
  };
  const call = (method: string, params: Record<string, JsonValue>, token?: string) => {
    const command: Command = {
      type: "call",
      method,
      params,
      ...(token === undefined ? {} : { confirmationToken: token }),
    };
    return core.run(command);
  };
  const entryOf = (id: string) => core.store.get().sessions[id];
  /** Sessions with a "Try again" running (the row offers "Stop trying" meanwhile). */
  const retrying = createStore<ReadonlySet<string>>(new Set());
  const setRetrying = (id: string, on: boolean) => {
    retrying.set((prev) => {
      const next = new Set(prev);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
  };
  const number = (result: { type: string }, key: string): number | null => {
    const reply = result as { result?: Record<string, JsonValue> };
    const value = reply.result?.[key];
    return typeof value === "number" ? value : null;
  };

  const markSeen = (id: string): Promise<void> => {
    if (core.store.get().held[id] !== undefined) return Promise.resolve();
    const pending = seenInFlight.get(id);
    if (pending !== undefined) return pending;
    const entry = entryOf(id);
    if (entry?.session["isUnseen"] !== true || seenFailed.has(id)) return Promise.resolve();
    const work = (async () => {
      try {
        await call("session/markAsSeen", { sessionId: id });
        core.patchSession(id, { isUnseen: false });
      } catch (thrown) {
        seenFailed.add(id);
        fail(thrown);
      } finally {
        seenInFlight.delete(id);
      }
    })();
    seenInFlight.set(id, work);
    return work;
  };

  const actions = {
    /** Children are removed only with their parent, including when called through a UI route. */
    deleteRefusal(id: string): string | null {
      const entry = entryOf(id);
      const parentId = entry?.session["parentSessionId"];
      const parent = typeof parentId === "string" ? entryOf(parentId) : undefined;
      const children = parent?.state?.["childSessions"];
      const owned =
        entry?.ownedByParent ??
        (parent !== undefined &&
          Array.isArray(children) &&
          children.some(
            (child) =>
              typeof child === "object" &&
              child !== null &&
              !Array.isArray(child) &&
              child["id"] === id,
          ));
      return owned ? "Subagent chats are removed when you delete their parent chat." : null;
    },
    markSeen,
    retrying,
    trustGuidance,

    /**
     * "Try again" for a stuck session: one bounded reopen attempt in the core. Returns true when
     * the session works again; a failure or a cancel leaves it stuck (a cancel shows no toast).
     */
    async retryReopen(id: string): Promise<boolean> {
      setRetrying(id, true);
      try {
        await core.run({ type: "retryReopen", sessionId: id });
        return true;
      } catch (thrown) {
        if (toCallError(thrown).error.code !== "cancelled") fail(thrown);
        return false;
      } finally {
        setRetrying(id, false);
      }
    },

    /** "Stop trying": ends the running "Try again" of a session at once. */
    async cancelReopen(id: string): Promise<boolean> {
      try {
        const result = await core.run({ type: "cancelReopen", sessionId: id });
        const reply = (result as { result?: Record<string, JsonValue> }).result;
        return reply?.["cancelled"] === true;
      } catch (thrown) {
        fail(thrown);
        return false;
      }
    },

    /** "Continue in a new session": same folder and profile, linked; opens the new session. */
    async continueInNew(id: string): Promise<string | null> {
      try {
        const result = await core.run({ type: "continueInNewSession", sessionId: id });
        if (result.type !== "session") return null;
        shell.actions.selectSession(result.snapshot.sessionId);
        return result.snapshot.sessionId;
      } catch (thrown) {
        fail(thrown);
        return null;
      }
    },

    /** Selects a session, loads its stored state if the app only has the listing row, marks it seen. */
    async open(id: string): Promise<void> {
      selectionEpoch += 1;
      keepUnread.delete(id);
      seenFailed.delete(id);
      shell.actions.selectSession(id);
      const entry = entryOf(id);
      if (entry === undefined) return;
      if (entry.state === null && !entry.localOnly) {
        try {
          await core.run({ type: "refreshSession", sessionId: id });
        } catch (thrown) {
          fail(thrown, id);
          return;
        }
      }
      await markSeen(id);
    },

    async rename(id: string, title: string): Promise<void> {
      const clean = title.trim();
      if (clean === "") return;
      try {
        const result = await call("session/rename", { sessionId: id, title: clean });
        // The row shows the title the core answered with (guarded), never the typed text.
        const named = (result as { result?: Record<string, JsonValue> }).result?.["title"];
        if (typeof named === "string") core.patchSession(id, { title: named });
      } catch (thrown) {
        fail(thrown);
      }
    },

    /** Marks a chat unread only after Vibe accepts the change. */
    async markUnread(id: string): Promise<void> {
      const epoch = selectionEpoch;
      const selected = shell.store.get().selected === id;
      const pendingSeen = seenInFlight.get(id);
      if (pendingSeen !== undefined) await pendingSeen;
      const state = core.store.get();
      const entry = entryOf(id);
      if (entry === undefined || markingUnread.has(id)) return;
      const parent = Object.values(state.subagentCards).find(
        (card) => card.sessionId === id,
      )?.parentSessionId;
      if (
        state.held[id] !== undefined ||
        (parent !== undefined && state.held[parent] !== undefined)
      )
        return;
      const summary = summarize(entry, state.stuck);
      if (
        summary.archived ||
        summary.localOnly ||
        summary.neverRan ||
        summary.stuck ||
        summary.unread
      )
        return;
      const title = sessionTitle(entry.session);
      markingUnread.add(id);
      try {
        await call("session/markAsUnseen", { sessionId: id });
        if (selected && shell.store.get().selected === id && epoch === selectionEpoch)
          keepUnread.add(id);
        core.patchSession(id, { isUnseen: true });
        announce(wording(TEXT.markedChatUnread, { title }));
      } catch {
        // Vibe can publish its committed state before the reply. If that update arrived, a lost
        // reply must not claim the chat is unchanged or immediately clear the confirmed mark.
        if (entryOf(id)?.session["isUnseen"] === true) {
          if (selected && shell.store.get().selected === id && epoch === selectionEpoch)
            keepUnread.add(id);
          announce(wording(TEXT.markedChatUnread, { title }));
        } else {
          toasts.push({
            kind: "error",
            bellKind: "failure",
            text: wording(TEXT.markChatUnreadFailed, { title }),
          });
        }
      } finally {
        markingUnread.delete(id);
        if (shell.store.get().selected === id && !keepUnread.has(id)) void markSeen(id);
      }
    },

    async pin(id: string, pinned: boolean): Promise<void> {
      try {
        const result = await call("session/pin", { sessionId: id, pinned });
        core.patchSession(id, {
          pinnedAt: pinned ? (number(result, "pinnedAt") ?? Date.now()) : null,
        });
      } catch (thrown) {
        fail(thrown);
      }
    },

    async archive(id: string, archived: boolean): Promise<void> {
      try {
        const result = await call("session/archive", { sessionId: id, archived });
        core.patchSession(
          id,
          archived
            ? { archivedAt: number(result, "archivedAt") ?? Date.now(), pinnedAt: null }
            : { archivedAt: null },
        );
        if (archived && shell.store.get().selected === id) shell.actions.selectSession(null);
      } catch (thrown) {
        fail(thrown);
      }
    },

    /**
     * Delete through the click's boolean contract; failure reporting is shared with the UI route.
     */
    async remove(id: string): Promise<boolean> {
      return (await actions.removeWithReason(id)).deleted;
    },

    /**
     * Delete with its refusal reason for the UI route: native confirmation, then the call with its
     * single-use token. Awaits the question about processes left running and reports failures once.
     */
    async removeWithReason(
      id: string,
    ): Promise<{ deleted: boolean; reason?: string; cleanupIncomplete?: true }> {
      const reason = actions.deleteRefusal(id);
      if (reason !== null) return { deleted: false, reason };
      const params = { sessionId: id };
      let cleanupIncomplete: boolean;
      try {
        const asked = await core.run({
          type: "requestConfirmation",
          method: "session/delete",
          params,
        });
        if (asked.type !== "confirmation")
          return {
            deleted: false,
            reason:
              "The chat could not be deleted because confirmation was not received. Try again.",
          };
        const answer = await call("session/delete", params, asked.token);
        cleanupIncomplete =
          answer.type === "reply" && obj(answer.result)?.["vwCleanupIncomplete"] === true;
      } catch (thrown) {
        // Windows refuses to remove a file another program still has open, and Vibe passes the raw exception on.
        // The person gets one plain sentence; the raw text stays in the app's log (the core logs every failed command).
        const message = toCallError(thrown).error.message;
        if (/\[WinError 32\]/.test(message)) {
          toasts.push({ kind: "error", bellKind: "failure", text: FILE_IN_USE });
          return { deleted: false, reason: FILE_IN_USE };
        }
        fail(thrown);
        return { deleted: false, reason: message };
      }
      core.forget(id);
      if (shell.store.get().selected === id) shell.actions.selectSession(null);
      await deps.afterDelete?.(id);
      if (cleanupIncomplete) {
        toasts.push({
          kind: "warn",
          bellKind: "failure",
          text: "The chat was deleted, but some of its files could not be removed.",
        });
        return { deleted: true, cleanupIncomplete: true };
      }
      return { deleted: true };
    },

    async revealFolder(id: string): Promise<void> {
      const cwd = entryOf(id)?.session["cwd"];
      if (typeof cwd !== "string") return;
      await actions.revealPath(cwd);
    },

    async revealPath(path: string): Promise<void> {
      try {
        await core.client.revealFolder(path);
      } catch (thrown) {
        fail(thrown);
      }
    },

    /** Native folder picker; remembers the choice as the folder of the next new session. */
    async pickFolder(): Promise<string | null> {
      try {
        const folder = await core.client.pickFolder();
        if (folder !== null) shell.actions.setNewFolder(folder, "picker");
        return folder;
      } catch (thrown) {
        fail(thrown);
        return null;
      }
    },

    /**
     * Starts a session in `cwd` (not trusted: trust is its own action) and opens it. A session in its own
     * copy of the repository starts through `worktrees.start`, never here. `origin` lowers the
     * start to the Debug API origin when a Debug API client chose the folder.
     */
    /** Starts a fresh chat with the current chat's project folder and access mode. */
    async startWithPlugins(id: string): Promise<string | null> {
      let entry = entryOf(id);
      if (entry?.runtime === undefined) {
        try {
          const reply = await core.run(
            { type: "call", method: "runtime/read", params: { sessionId: id } },
            { origin: "window" },
          );
          const result = reply.type === "reply" ? reply.result : null;
          const runtime =
            typeof result === "object" && result !== null && !Array.isArray(result)
              ? result["runtime"]
              : null;
          if (typeof runtime === "object" && runtime !== null && !Array.isArray(runtime))
            core.setRuntime(id, runtime);
          entry = entryOf(id);
        } catch (thrown) {
          fail(thrown);
          return null;
        }
      }
      const session = entry?.state?.["session"];
      const stateSession =
        typeof session === "object" && session !== null && !Array.isArray(session)
          ? session
          : entry?.session;
      const cwd = stateSession?.["cwd"];
      const workspace = stateSession?.["workspaceRoots"];
      const workspaceRoots = Array.isArray(workspace)
        ? workspace.filter((root): root is string => typeof root === "string")
        : [];
      const runtime = entry?.runtime;
      const active =
        typeof runtime === "object" && runtime !== null && !Array.isArray(runtime)
          ? runtime["activeAgent"]
          : null;
      const agent =
        typeof active === "object" && active !== null && !Array.isArray(active)
          ? active["name"]
          : null;
      const policy = currentModeId(runtime, stateSession, entry?.accessMode);
      if (typeof cwd !== "string" || typeof agent !== "string" || policy === null) {
        fail(
          new Error(
            "The chat's folder and access mode could not be read. Reopen it and try again.",
          ),
        );
        return null;
      }
      try {
        const result = await core.run(
          {
            type: "startSession",
            agentConfig: {
              cwd,
              agent: agent === "vw-plan" ? "default" : agent,
              approvalPolicy: policy,
              ...(workspaceRoots.length === 0 ? {} : { workspaceRoots }),
            },
          },
          { origin: "window" },
        );
        if (result.type !== "session") return null;
        shell.actions.selectSession(result.snapshot.sessionId);
        return result.snapshot.sessionId;
      } catch (thrown) {
        fail(thrown);
        return null;
      }
    },
    async startIn(cwd: string): Promise<string | null> {
      try {
        const result = await core.run({ type: "startSession", agentConfig: { cwd } });
        if (result.type !== "session") return null;
        const started = result.snapshot.sessionId;
        // Every session has its own channel on the multiplexed server, so an earlier
        // empty session stays usable: nothing is dropped here.
        shell.actions.selectSession(started);
        return started;
      } catch (thrown) {
        fail(thrown);
        return null;
      }
    },

    /** What Vibe says about trust for `cwd` (status, files that would load, and whether it can be trusted). */
    async trustStatus(
      cwd: string,
    ): Promise<{ status: string; files: string[]; canTrust: boolean } | null> {
      try {
        const result = await call("workspace/trust/status", { cwd });
        const parsed = parseTrustStatus((result as { result?: JsonValue }).result);
        return {
          status: parsed.status ?? "untrusted",
          files: parsed.files,
          canTrust: parsed.canTrust,
        };
      } catch (thrown) {
        fail(thrown);
        return null;
      }
    },

    /** The explicit trust action for one folder. Only a natively picked folder is accepted by the gate. */
    async trust(cwd: string): Promise<boolean> {
      trustGuidance.set(null);
      try {
        await call("workspace/trust/decision", { decision: "trust_cwd", cwd });
        return true;
      } catch (thrown) {
        if (thrown instanceof CoreCallError && thrown.error.code === "denied") {
          trustGuidance.set(TRUST_PICK_GUIDANCE);
        } else if (
          thrown instanceof CoreCallError &&
          (thrown.error.code === "invalidParams" || thrown.error.code === "serverError") &&
          /No workspace trust decision is available/i.test(thrown.error.message)
        ) {
          trustGuidance.set(NO_PROJECT_SETTINGS_TO_TRUST);
        } else fail(thrown);
        return false;
      }
    },

    /**
     * Tells the core which session the main view shows whenever the selection changes, so the core
     * reads a detached session (`viewSession`) or keeps its live channel open however long it is idle.
     * Failures use the usual toast. Returns a stop function.
     */
    watchViewed(): () => void {
      let last: string | null | undefined;
      const send = (): void => {
        const selected = shell.store.get().selected;
        if (selected === last) return;
        last = selected;
        const command: Command =
          selected === null
            ? { type: "viewSession" }
            : { type: "viewSession", sessionId: selected };
        core
          .run(command)
          .then((result) => {
            if (
              result.type === "session" &&
              result.snapshot.sessionId !== selected &&
              shell.store.get().selected === selected
            ) {
              shell.actions.selectSession(result.snapshot.sessionId);
            }
          })
          .catch((thrown: unknown) => {
            fail(thrown, selected ?? undefined);
          });
      };
      send();
      return shell.store.subscribe(send);
    },

    /**
     * Marks the open session seen whenever Vibe reports it unseen while the window has focus (a turn
     * that finishes in the session you are looking at must not leave a dot). Returns a stop function.
     */
    watchSeen(focused: () => boolean): () => void {
      let previous = shell.store.get().selected;
      const check = (): void => {
        const id = shell.store.get().selected;
        if (id !== previous) {
          if (previous !== null) keepUnread.delete(previous);
          previous = id;
          selectionEpoch += 1;
        }
        if (id !== null && focused() && !keepUnread.has(id) && !markingUnread.has(id))
          void markSeen(id);
      };
      const offCore = core.store.subscribe(check);
      const offShell = shell.store.subscribe(check);
      return () => {
        offCore();
        offShell();
      };
    },
  };
  return actions;
}

/** The actions type. */
export type SessionActions = ReturnType<typeof createSessionActions>;
