/**
 * `ui/voice` with `read` (or no action) is a pure state read: it answers while another Debug API action holds the
 * one busy slot (Stop waiting for its text, any running action), and it neither takes that slot nor changes it.
 * A real voice action stays an action: it answers busy while the slot is held.
 *
 * PREDICT: before the read predicate, the read is treated as an action and answers `state: "busy"` during the held
 * action; after it, the read answers the dictation, voice chat and narration state and the slot stays with the holder.
 */
import { describe, expect, it } from "vitest";
import { renderShell } from "./support/renderShell";
import type { Rig } from "./support/renderShell";

/** Holds the busy slot with a route whose answer never comes (like Stop waiting for the text). */
async function holdSlot(app: Rig["app"]): Promise<void> {
  app.uiControl.register(
    "hold-test",
    () => new Promise<never>(() => undefined),
  );
  const held = await app.uiControl.handle(
    { id: "hold", name: "hold-test", body: {} },
    () => Promise.resolve(),
  );
  expect(held).toMatchObject({ ok: true, pending: true });
}

describe("ui/voice read while an action holds the slot", () => {
  it.each([
    ["an explicit read", { action: "read" }],
    ["no action", {}],
    ["no body", undefined],
  ])(
    "answers %s without busy and leaves the slot alone",
    async (_name, body) => {
      const { app } = await renderShell();
      await holdSlot(app);
      const before = app.uiControl.servingAction();
      const reply = await app.uiControl.handle(
        { id: "read", name: "voice", body },
        () => Promise.resolve(),
      );
      expect(reply).toMatchObject({
        ok: true,
        value: { dictation: { phase: "idle" }, narration: {}, voiceChat: {} },
      });
      expect(reply).not.toHaveProperty("pending");
      expect(app.uiControl.servingAction()).toBe(before);
      // The slot still belongs to the holder: another action is still told busy.
      const other = await app.uiControl.handle(
        { id: "other", name: "hold-test", body: {} },
        () => Promise.resolve(),
      );
      expect(other).toMatchObject({ ok: true, value: { state: "busy" } });
    },
  );

  it("still treats a real voice action as an action (busy while the slot is held)", async () => {
    const { app } = await renderShell();
    await holdSlot(app);
    for (const action of ["stop", "cancel", "readAloud", "stopNarration"]) {
      const reply = await app.uiControl.handle(
        { id: `act-${action}`, name: "voice", body: { action } },
        () => Promise.resolve(),
      );
      expect(reply, action).toMatchObject({
        ok: true,
        value: { state: "busy" },
      });
    }
  });

  it("runs a real voice action as an action when nothing holds the slot", async () => {
    const { app } = await renderShell();
    const reply = await app.uiControl.handle({
      id: "stop-free",
      name: "voice",
      body: { action: "stop" },
    });
    expect(reply).not.toMatchObject({ value: { state: "busy" } });
  });
});
