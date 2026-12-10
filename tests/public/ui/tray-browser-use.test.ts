/** The tray's list of chats using the built-in browser: only chats whose turn runs
 * with the agent working in the browser, and a tray pick runs only for a listed chat.
 *
 * PREDICT (written before the module): the import fails, so every test fails.
 */
import { describe, expect, it, vi } from "vitest";

import type { BrowserState } from "../../../ui/src/protocol/core";
import type { App } from "../../../ui/src/features/shell/AppContext";
import type { Browser } from "../../../ui/src/features/preview/browser";
import {
  chatsUsingBrowser,
  runTrayAction,
} from "../../../ui/src/features/preview/trayBrowserUse";

const agent = (over: Partial<BrowserState>): BrowserState => ({
  sessionId: "chat",
  agentActive: false,
  inFlight: false,
  stopped: false,
  lastAgentAtMs: null,
  log: [],
  receipts: [],
  ...over,
});

const running = (title: string) => ({
  session: { title, status: { type: "running", activeTurnId: "t1" } },
  state: {},
});

function rig(
  sessions: Record<string, unknown>,
  states: Record<string, BrowserState>,
  run = vi.fn(() => Promise.resolve({})),
  stop = vi.fn(() => Promise.resolve(true)),
) {
  const app = {
    core: { store: { get: () => ({ sessions }) }, run },
    composer: { actions: { stop } },
  } as unknown as App;
  const browser = { store: { get: () => ({ states }) } } as unknown as Browser;
  return { app, browser, run, stop };
}

describe("chats using the browser", () => {
  it("lists a running chat whose agent works in the browser", () => {
    const { app, browser } = rig(
      { a: running("Taxes") },
      { a: agent({ sessionId: "a", inFlight: true }) },
    );
    expect(chatsUsingBrowser(app, browser)).toEqual([
      { id: "a", name: "Taxes" },
    ]);
  });

  it("leaves out an idle agent, a stopped one and a chat without a running turn", () => {
    const idleTurn = {
      session: { title: "Idle", status: { type: "idle" } },
      state: {},
    };
    const { app, browser } = rig(
      { a: running("Idle agent"), b: running("Stopped"), c: idleTurn },
      {
        a: agent({ sessionId: "a" }),
        b: agent({ sessionId: "b", inFlight: true, stopped: true }),
        c: agent({ sessionId: "c", inFlight: true }),
      },
    );
    expect(chatsUsingBrowser(app, browser)).toEqual([]);
  });
});

describe("a tray pick", () => {
  const listed = [{ id: "a", name: "Taxes" }];

  it("stops a listed chat with the window's own stop", async () => {
    const { app, stop } = rig({}, {});
    await runTrayAction(app, listed, { action: "stop", sessionId: "a" });
    expect(stop).toHaveBeenCalledWith("a");
  });

  it("pauses a listed chat's browser access with the window's own pause", async () => {
    const { app, run } = rig({}, {});
    await runTrayAction(app, listed, { action: "pause", sessionId: "a" });
    expect(run).toHaveBeenCalledWith({
      type: "pausedTools",
      request: { op: "pause", sessionId: "a", place: "the Vibe Work browser" },
    });
  });

  it("does nothing for a chat the list did not name", async () => {
    const { app, run, stop } = rig({}, {});
    await runTrayAction(app, listed, { action: "stop", sessionId: "other" });
    await runTrayAction(app, listed, { action: "pause", sessionId: "other" });
    expect(stop).not.toHaveBeenCalled();
    expect(run).not.toHaveBeenCalled();
  });
});
