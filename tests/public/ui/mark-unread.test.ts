/** Marking a chat unread waits for the server and reports a failure without changing the row. */
import { describe, expect, it, vi } from "vitest";
import { initialCore } from "../../../ui/src/state/coreModel";
import type { CoreController } from "../../../ui/src/state/coreStore";
import { createStore } from "../../../ui/src/state/createStore";
import { createSessionActions } from "../../../ui/src/state/sessionActions";
import type { Shell } from "../../../ui/src/state/shellStore";
import { createToasts } from "../../../ui/src/state/toastStore";

function rig(selected: string | null = null) {
  const store = createStore({
    ...initialCore,
    sessions: {
      a: {
        id: "a",
        session: { id: "a", title: "Notes", isUnseen: false },
        localOnly: false,
        openCallbackIds: [],
      },
    },
  });
  let finish: (value: unknown) => void = () => undefined;
  let reject: (reason: Error) => void = () => undefined;
  const pending = new Promise((resolve, fail) => {
    finish = resolve;
    reject = fail;
  });
  const patchSession = vi.fn();
  const run = vi.fn(() => pending);
  const core = {
    store,
    run,
    patchSession,
  } as unknown as CoreController;
  const shell = {
    store: createStore({ selected }),
    actions: {},
  } as unknown as Shell;
  const toasts = createToasts();
  return {
    actions: createSessionActions({ core, shell, toasts }),
    store,
    run,
    patchSession,
    toasts,
    finish,
    reject,
  };
}

describe("mark unread confirmation", () => {
  it("patches only after the server answers", async () => {
    const r = rig();
    const result = r.actions.markUnread("a");
    expect(r.patchSession).not.toHaveBeenCalled();
    r.finish({ type: "reply", result: {} });
    await result;
    expect(r.patchSession).toHaveBeenCalledWith("a", { isUnseen: true });
  });
  it("leaves the row unchanged and reports failure", async () => {
    const r = rig();
    const result = r.actions.markUnread("a");
    r.reject(new Error("failed"));
    await result;
    expect(r.patchSession).not.toHaveBeenCalled();
    expect(r.toasts.store.get().map((t) => t.text)).toEqual([
      "Could not mark “Notes” as unread. The chat is unchanged. Try again.",
    ]);
  });
});

it("waits for an earlier mark-as-seen before marking the same chat unread", async () => {
  const store = createStore({
    ...initialCore,
    sessions: {
      a: {
        id: "a",
        session: { id: "a", title: "Notes", isUnseen: true },
        localOnly: false,
        openCallbackIds: [],
      },
    },
  });
  let finishSeen: (value: unknown) => void = () => undefined;
  const seen = new Promise((resolve) => {
    finishSeen = resolve;
  });
  const run = vi.fn((command: { method?: string }) =>
    command.method === "session/markAsSeen"
      ? seen
      : Promise.resolve({ type: "reply", result: {} }),
  );
  const patchSession = vi.fn((_id: string, patch: { isUnseen: boolean }) => {
    store.set((state) => ({
      ...state,
      sessions: {
        ...state.sessions,
        a: {
          ...state.sessions.a,
          session: { ...state.sessions.a.session, ...patch },
        },
      },
    }));
  });
  const core = { store, run, patchSession } as unknown as CoreController;
  const shell = {
    store: createStore({ selected: null }),
    actions: {},
  } as unknown as Shell;
  const actions = createSessionActions({ core, shell, toasts: createToasts() });
  const reading = actions.markSeen("a");
  patchSession("a", { isUnseen: false });
  const unreading = actions.markUnread("a");
  expect(run).toHaveBeenCalledTimes(1);
  finishSeen({ type: "reply", result: {} });
  await Promise.all([reading, unreading]);
  expect(run).toHaveBeenCalledTimes(2);
  expect(store.get().sessions.a.session.isUnseen).toBe(true);
});

it("keeps the server-confirmed unread state when the reply is lost after the update", async () => {
  const r = rig();
  const result = r.actions.markUnread("a");
  r.store.set((state) => ({
    ...state,
    sessions: {
      ...state.sessions,
      a: {
        ...state.sessions.a,
        session: { ...state.sessions.a.session, isUnseen: true },
      },
    },
  }));
  r.reject(new Error("connection lost after server update"));
  await result;
  expect(r.store.get().sessions.a.session.isUnseen).toBe(true);
  expect(r.toasts.store.get()).toEqual([]);
});

it("keeps a selected chat unread when its confirmed update precedes a lost reply", async () => {
  const r = rig("a");
  const stop = r.actions.watchSeen(() => true);
  const result = r.actions.markUnread("a");
  r.store.set((state) => ({
    ...state,
    sessions: {
      ...state.sessions,
      a: {
        ...state.sessions.a,
        session: { ...state.sessions.a.session, isUnseen: true },
      },
    },
  }));
  r.reject(new Error("connection lost after server update"));
  await result;
  expect(r.run).toHaveBeenCalledTimes(1);
  expect(r.toasts.store.get()).toEqual([]);
  stop();
});
