/**
 * The notification controller: keeps the level setting, watches the core model for changes that
 * call for an OS notification (`osNotify.ts`), asks the host to show them, and records what it
 * asked for (the `notifications` UI-control route reads that record in tests).
 * Depends on: createStore, coreModel, osNotify, protocol/client types, persist. Called by: features/shell/createApp.ts
 * (creates it), features/sessions/useSessionWiring.ts (starts its watch), the Settings page (level, status),
 * features/sessions/sessionRoutes.ts (the `notifications` route).
 * Invariants:
 * - Only the host can show an OS notification; this module never touches a browser Notification.
 * - A host failure (no notification service, rate cap) is kept as `error` for the settings row:
 *   "Off in system settings" when the host reports the OS refused; it never throws to the caller.
 * - `focusOverride` (a test hook behind the Debug API route) replaces the real focus signal; `null`
 *   means real. It only changes whether a notification is shown, never what it says.
 * - With the real signal and the webview unfocused, a notification carries `skipWhenAppInFront`: the host shows
 *   nothing while one of the app's own windows (such as the confirmation window of that very request) is in front,
 *   so the request the person is looking at is not announced over it; behind another app the toast shows.
 * - With the real signal, a request shown in the app's own confirmation window always carries `skipWhenAppInFront`,
 *   whichever chat is on screen: that window comes in front by itself, so while the app is in front the toast would
 *   only repeat it. A card of a chat that is not on screen still gets its toast while the webview has the focus.
 * - The log is bounded (`LOG_MAX`).
 */
import { savePreference } from "./persist";

import { statusType } from "./sessionSummary";
import { pendingHistoryAsks } from "../features/transcript/model/protectedChange";
import type { CoreClient, OsNotification } from "../protocol/client/types";
import { toCallError } from "../protocol/client/types";
import { type CoreState, subagentCardsOf } from "./coreModel";
import { type Store, createStore } from "./createStore";
import type { ToastSpec } from "./notifications";
import {
  ASK_UPDATE_WAIT_MS as WAIT_MS,
  callbackEntry,
  stoppedWaitingText,
  toolTransport,
  waitingCardOpen,
  waitingFate,
} from "./askBell";
import type { AskRecord } from "../protocol/core";
import {
  DEFAULT_NOTIFY_LEVEL,
  fullTextFor,
  hostedCardTransition,
  hostedCards,
  type NotifyLevel,
  NOTIFY_LEVELS,
  shouldNotify,
  textFor,
  transitions,
} from "./osNotify";

const LEVEL_KEY = "vw.notifyLevel";
const LOG_MAX = 50;

/** Notification settings and what happened. */
export interface NotifyState {
  level: NotifyLevel;
  /** Test override for window focus; `null` = the real signal. */
  focusOverride: boolean | null;
  /** The last host failure, or `null`. */
  error: string | null;
  /** Notifications requested from the host, newest last. */
  log: readonly OsNotification[];
}

function loadLevel(): NotifyLevel {
  try {
    const stored = localStorage.getItem(LEVEL_KEY);
    return NOTIFY_LEVELS.find((l) => l === stored) ?? DEFAULT_NOTIFY_LEVEL;
  } catch {
    return DEFAULT_NOTIFY_LEVEL;
  }
}

/** The core's record for a waiting entry's id: a native ask's own id, a card's `callback:{id}` or `proposal:{id}`. */
function recordOf(core: CoreState, id: string): AskRecord | undefined {
  return (
    core.askRecords[id] ?? core.askRecords[`callback:${id}`] ?? core.askRecords[`proposal:${id}`]
  );
}

/** The real focus signal: the document is visible and has focus. */
export function documentFocused(): boolean {
  return typeof document !== "undefined" && document.hasFocus() && !document.hidden;
}

/** The controller. */
export function createNotifier(options: { persist?: boolean } = {}) {
  const store: Store<NotifyState> = createStore<NotifyState>({
    level: options.persist === false ? DEFAULT_NOTIFY_LEVEL : loadLevel(),
    focusOverride: null,
    error: null,
    log: [],
  });
  return {
    store,
    /** Sets the level (and remembers it). */
    setLevel(level: NotifyLevel): void {
      store.set((s) => ({ ...s, level }));
      if (options.persist === false) return;
      try {
        savePreference(LEVEL_KEY, level);
      } catch {
        // Not remembered; the setting still applies for this run.
      }
    },
    /** Overrides the focus signal (`null` = real). */
    setFocusOverride(focused: boolean | null): void {
      store.set((s) => ({ ...s, focusOverride: focused }));
    },
    /**
     * Watches `core` and notifies through its client. `openSession` returns the session open in the
     * window. `record` saves full text for the in-app notification panel, when available; `forget` removes a
     * waiting entry after your own answer, `update` rewrites it when the ask ran out.
     * Returns the function that stops watching.
     */
    watch(
      core: { store: Store<CoreState>; client: CoreClient },
      openSession: () => string | null,
      record?: (spec: ToastSpec) => number,
      forget?: (id: number) => void,
      update?: (id: number, spec: ToastSpec) => void,
    ): () => void {
      let last = core.store.get();
      const seenCallbacks = new Set<string>();
      const retainedCallbacks = new Map<
        string,
        {
          id: number;
          sessionId: string;
          callbackId: string;
          closedAt?: number;
          stopped?: true;
          ended?: true;
          shown?: Promise<void>;
          withdrawn?: true;
        }
      >();
      const withdraw = (retained: { id: number; shown?: Promise<void>; withdrawn?: true }) => {
        if (retained.shown === undefined || retained.withdrawn === true) return;
        retained.withdrawn = true;
        // Native Show can still be in flight when the answer arrives; removal must follow it.
        void retained.shown.then(() => core.client.dismissOs(retained.id)).catch(() => undefined);
      };
      let deadline: ReturnType<typeof setTimeout> | undefined;
      const refresh = () => {
        clearTimeout(deadline);
        deadline = undefined;
        let nextWait = Infinity;
        const next = core.store.get();
        const found = transitions(last, next);
        // A loaded child chat announced its callback before the parent's subagent card arrived: the one entry now
        // opens the parent, which shows the card (the child's view has none). Still one entry per card.
        const hosted = hostedCards(next);
        for (const [key, retained] of [...retainedCallbacks]) {
          const host = hosted.get(retained.callbackId);
          if (host === undefined || host === retained.sessionId || retained.stopped === true)
            continue;
          const moved = hostedCardTransition(next, host, retained.callbackId);
          update?.(retained.id, {
            kind: "info",
            bellKind: "approval",
            text: fullTextFor(moved),
            sessionId: host,
          });
          retainedCallbacks.delete(key);
          const movedKey = `${host}\u0000${retained.callbackId}`;
          seenCallbacks.add(movedKey);
          retainedCallbacks.set(movedKey, { ...retained, sessionId: host });
        }
        for (const [key, retained] of retainedCallbacks) {
          // Metadata may arrive after callbacksChanged. A transport callback never asks the person.
          if (toolTransport(next, retained.sessionId, retained.callbackId)) {
            withdraw(retained);
            forget?.(retained.id);
            retainedCallbacks.delete(key);
            continue;
          }
          const was = last.sessions[retained.sessionId];
          const now = next.sessions[retained.sessionId];
          if (
            statusType(was?.session ?? {}) === "running" &&
            ["idle", "failed"].includes(statusType(now?.session ?? {}))
          )
            retained.ended = true;
          const ended =
            retained.ended === true &&
            callbackEntry(next, retained.sessionId, retained.callbackId)?.["vwToolAsk"] === true;
          if (
            ended ||
            recordOf(next, retained.callbackId) !== undefined ||
            next.answeredBy[retained.callbackId] !== undefined ||
            (next.asks[retained.callbackId] === undefined &&
              !next.sessions[retained.sessionId]?.openCallbackIds.includes(retained.callbackId) &&
              !pendingHistoryAsks(next.sessions[retained.sessionId]?.state?.["history"]).includes(
                retained.callbackId,
              ) &&
              !subagentCardsOf(
                next.subagentCards,
                retained.sessionId,
                next.sessions[retained.sessionId]?.state?.["childSessions"],
              ).some((card) => card.callbackId === retained.callbackId))
          ) {
            // A recorded answer removes the waiting entry.
            const fate = waitingFate(
              recordOf(next, retained.callbackId),
              next.answeredBy[retained.callbackId],
            );
            // The record normally arrives with the close. One that is late cannot keep a stale "needs your answer"
            // entry, and the entry is not deleted either (it may have run out): after WAIT_MS it says the session
            // stopped waiting, stays until dismissed, and a record that comes later still decides.
            retained.closedAt ??= performance.now();
            if (fate.kind === "wait") {
              // A waiting receipt can end the transport callback while its card still waits for the person.
              if (
                !ended &&
                (next.asks[`callback:${retained.callbackId}`] !== undefined ||
                  waitingCardOpen(next, retained.sessionId, retained.callbackId))
              ) {
                delete retained.closedAt;
                continue;
              }
              withdraw(retained);
              if (
                retained.stopped === undefined &&
                (ended || performance.now() - retained.closedAt >= WAIT_MS)
              ) {
                retained.stopped = true;
                update?.(retained.id, {
                  kind: "info",
                  bellKind: "approval",
                  text: stoppedWaitingText(next, retained.sessionId, retained.callbackId),
                  sessionId: retained.sessionId,
                });
              }
              if (retained.stopped === undefined)
                nextWait = Math.min(nextWait, WAIT_MS - (performance.now() - retained.closedAt));
              continue;
            }
            withdraw(retained);
            forget?.(retained.id);
            retainedCallbacks.delete(key);
          }
        }
        last = next;
        const state = store.get();
        const focused = state.focusOverride ?? documentFocused();
        // The real signal only: a webview without focus may be behind the app's own confirmation window.
        const hostDecidesFocus = state.focusOverride === null && !focused;
        const open = openSession();
        for (const t of found) {
          const callbackKey =
            t.callbackId === undefined ? null : `${t.sessionId}\u0000${t.callbackId}`;
          if (callbackKey !== null) {
            if (seenCallbacks.has(callbackKey)) continue;
            seenCallbacks.add(callbackKey);
          }
          const announce = shouldNotify(state.level, t, { focused, openSessionId: open });
          const skipWhenAppInFront =
            hostDecidesFocus || (state.focusOverride === null && t.inConfirmationWindow === true);
          // Waiting cards and stopped work belong in the bell even while the user is looking.
          // Finished turns are retained only when the user's level and attention warrant it.
          if (t.kind === "finished" && !announce) continue;
          const notificationId = record?.({
            kind: t.kind === "error" ? "error" : "info",
            bellKind:
              t.kind === "permission" ? "approval" : t.kind === "error" ? "failure" : "finished",
            text: fullTextFor(t),
            sessionId: t.sessionId,
          });
          const notification: OsNotification = {
            sessionId: t.sessionId,
            ...(notificationId !== undefined &&
            Number.isInteger(notificationId) &&
            notificationId > 0 &&
            notificationId <= 0xffff_ffff
              ? { notificationId }
              : {}),
            ...textFor(t),
            ...(skipWhenAppInFront ? { skipWhenAppInFront: true } : {}),
          };
          if (callbackKey !== null && notificationId !== undefined && t.callbackId !== undefined)
            retainedCallbacks.set(callbackKey, {
              id: notificationId,
              sessionId: t.sessionId,
              callbackId: t.callbackId,
            });
          if (!announce) continue;
          store.set((s) => ({ ...s, log: [...s.log, notification].slice(-LOG_MAX) }));
          const shown = core.client.notifyOs(notification);
          const retained = callbackKey === null ? undefined : retainedCallbacks.get(callbackKey);
          if (retained !== undefined) retained.shown = shown;
          shown.then(
            () => {
              store.set((s) => (s.error === null ? s : { ...s, error: null }));
            },
            (thrown: unknown) => {
              const message = toCallError(thrown).error.message;
              store.set((s) => ({ ...s, error: message }));
            },
          );
        }
        if (Number.isFinite(nextWait)) deadline = setTimeout(refresh, Math.max(0, nextWait));
      };
      const unsubscribe = core.store.subscribe(refresh);
      return () => {
        unsubscribe();
        clearTimeout(deadline);
      };
    },
  };
}

/** The notifier the app uses. */
export type Notifier = ReturnType<typeof createNotifier>;
