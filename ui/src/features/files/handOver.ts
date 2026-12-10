/**
 * "Send to Vibe Work": what other programs handed over (files and folders from a right-click menu, text from the
 * macOS text service) becomes chips in the message box of the open chat, or of the new-chat view when no chat is
 * open, and the box gets the focus. Files use the composer's document attachment reader, folders are references,
 * and selected text is quoted data.
 * Depends on: the client's `handOver`, the composer facade, the file chip builders, home, composerFocus.
 * Called by: `useHandOverWiring` (the shell), tests.
 * Invariants: only chips are added: never text in the box, never a send; a chip already in the box is not added
 * twice; what was refused and what was added is written in the box's note line (a status region, so it is read
 * out), also while a missing key owns the hint line. A hand-over that could not be read says so there, with a Try again
 * (`retryHandOver`), and waits in the app until it is read; one the app quit with is named at the next start (the
 * host's inbox remembers names only).
 */
import { useEffect } from "react";

import type { HandOverView } from "../../protocol/client/types";
import type { HandOverCapture } from "../../state/composerHandOver";
import { requestComposerFocus } from "../../state/composerFocus";
import { NEW_CHAT } from "../../state/newChatKey";
import { readFailedText } from "../../state/readFailed";
import { useApp } from "../shell/AppContext";
import type { App } from "../shell/AppContext";
import { goHome } from "../shell/home";
import { folderChip } from "./model/context";

/** "Selected text from Mail · 812 characters". */
function textChipLabel(text: string, from: string | undefined): string {
  const count = `${text.length.toLocaleString("en-US")} character${text.length === 1 ? "" : "s"}`;
  return from === undefined ? `Selected text · ${count}` : `Selected text from ${from} · ${count}`;
}

function counted(n: number, one: string, many: string): string {
  return `${String(n)} ${n === 1 ? one : many}`;
}

/** The box a hand-over was placed in and the note line it earned (none when nothing was added or refused). */
interface Placed {
  target: string;
  /** The host batch this hand-over came with. */
  batch: number;
  /** "Added to your message: ..." or null. */
  added: string | null;
  /** "name: reason" of what was not added. */
  refused: string[];
}

/**
 * Puts one hand-over into the open chat's box (else the new-chat view's) and returns its note for the caller to
 * show: several hand-overs taken together share one note, so none replaces another's. Shows the work view (leaving
 * Settings or another page) and focuses the box.
 */
async function placeHandOver(
  app: App,
  view: HandOverView,
  sources: Map<string, { target: string; uri: string }>,
  target: string,
): Promise<Placed | null> {
  const facade = app.composer.actions;
  if (facade === null) return null;
  goHome(app);
  const shell = app.shell.store.get();
  const cwd =
    target === NEW_CHAT ? shell.newFolder : app.core?.store.get().sessions[target]?.session["cwd"];
  const project = typeof cwd === "string" ? cwd : null;
  const present = () => app.composer.store.get().context[target] ?? [];
  let files = 0;
  let folders = 0;
  const documents = app.documents;
  const refused = [...view.refused];
  for (const [key, prior] of sources) {
    if (!(app.composer.store.get().context[prior.target] ?? []).some((c) => c.uri === prior.uri))
      sources.delete(key);
  }
  for (const { path, document } of view.files) {
    const key = JSON.stringify([target, path]);
    const prior = sources.get(key);
    if (prior?.target === target) {
      if (prior.uri !== `vw://doc/${document.id}`)
        await documents?.actions.remove(target, document.id);
      files += 1;
      continue;
    }
    if (documents === null) continue;
    const placed = await documents.actions.attach(target, [document]);
    refused.push(...placed.refused);
    if (placed.added.length > 0) {
      sources.set(key, { target, uri: `vw://doc/${document.id}` });
      files += 1;
    }
  }
  for (const path of view.folders) {
    const chip = folderChip({ path, project });
    if (!present().some((item) => item.source === "folder" && item.text === chip.text))
      facade.insertContext(target, chip);
    folders += 1;
  }
  let text = false;
  if (view.text !== null) {
    const label = textChipLabel(view.text.text, view.text.from);
    if (!present().some((item) => item.source === "selection" && item.text === view.text?.text))
      facade.insertContext(target, { source: "selection", label, text: view.text.text });
    text = true;
  }
  const added = [
    files > 0 ? counted(files, "file", "files") : null,
    folders > 0 ? counted(folders, "folder", "folders") : null,
    text ? "the selected text" : null,
  ].filter((part) => part !== null);
  const addedNote = added.length > 0 ? `Added to your message: ${added.join(", ")}.` : null;
  requestComposerFocus(target);
  return {
    target,
    batch: view.batch,
    added: addedNote,
    refused: refused.map((r) => `${r.name}: ${r.reason}`),
  };
}

/** Says in the open chat's box (else the new-chat view's) that a hand-over could not be read, with a Try again. */
function readFailed(app: App, thrown: unknown): void {
  const target = app.shell.store.get().selected ?? NEW_CHAT;
  app.composer.handOverReadFailed(target, readFailedText("what was sent to Vibe Work", thrown));
}

/** The Try again of each app's failed read (set while the shell's wiring listens). */
const retries = new WeakMap<App, () => void>();

/** "Try again" in the note of a hand-over that could not be read: connects again if needed, then reads. */
export function retryHandOver(app: App): void {
  retries.get(app)?.();
}

/** Takes every waiting hand-over and places each; a failed read says so and leaves them waiting. */
async function takeHandOvers(
  app: App,
  sources: Map<string, { target: string; uri: string }>,
): Promise<void> {
  const client = app.core?.client.handOver;
  if (client === undefined) return;
  // The box is chosen ONCE per take, before anything is awaited: every view of this batch lands in it, so the batch
  // belongs to exactly one composer even when the selection changes while a file is read.
  const target = app.shell.store.get().selected ?? NEW_CHAT;
  let views: HandOverView[];
  try {
    views = await client.take();
  } catch (thrown) {
    readFailed(app, thrown);
    return;
  }
  // One note per box for everything taken together; the store keeps earlier "Not added" items beside them, so a file
  // named as not received at the last start is not hidden by a hand-over that arrives later.
  const notes = new Map<string, { added: string[]; refused: string[]; batches: Set<number> }>();
  for (const view of views) {
    const placed = await placeHandOver(app, view, sources, target);
    if (placed === null) continue;
    const entry = notes.get(placed.target) ?? {
      added: [],
      refused: [],
      batches: new Set<number>(),
    };
    if (placed.added !== null) entry.added.push(placed.added);
    entry.refused.push(...placed.refused);
    entry.batches.add(placed.batch);
    notes.set(placed.target, entry);
  }
  const empty: number[] = [];
  for (const [target, entry] of notes) {
    const batches = [...entry.batches];
    app.composer.handOverNote(
      target,
      entry.added.length > 0 ? entry.added.join(" ") : null,
      entry.refused,
      batches,
    );
    // A batch that left nothing to read (no chip added, nothing refused) has nothing to keep remembering. Every
    // other batch is acknowledged only when the person deals with that box's note (`finishHandOverSend`, `acknowledgeHandOverOnRetry`): a render
    // is not proof that it was seen (a folded chat, an editor slot or an overlay keep the box mounted).
    const kept = app.composer.store.get().handOverBatches[target] ?? [];
    empty.push(...batches.filter((batch) => !kept.includes(batch)));
  }
  if (empty.length > 0) void client.shown(empty).catch(() => undefined);
}

/**
 * What the person acts on when pressing Send or Try again in a box: the note entries (and host batches) it carries at
 * that moment. Capture it at the press; a hand-over that arrives while the send is awaited is not in it.
 */
export function captureHandOver(app: App, sessionId: string): HandOverCapture {
  return app.composer.handOverCapture(sessionId);
}

/**
 * The person's message was sent from the box: the captured entries leave the note and the app forgets exactly the
 * captured batches. Called only from the UI's own send, after it succeeded (never from a plugin refresh, a turn retry
 * or an API send, and never when the send failed).
 */
export function finishHandOverSend(app: App, sessionId: string, captured: HandOverCapture): void {
  app.composer.handOverRelease(sessionId, captured);
  if (captured.batches.length > 0)
    void app.core?.client.handOver?.shown(captured.batches).catch(() => undefined);
}

/** Try again was pressed: the batches its note carried are acknowledged (the re-take brings what is still waiting). */
export function acknowledgeHandOverOnRetry(app: App, sessionId: string): void {
  const captured = captureHandOver(app, sessionId);
  if (captured.batches.length === 0) return;
  app.composer.handOverAcknowledged(sessionId, captured);
  void app.core?.client.handOver?.shown(captured.batches).catch(() => undefined);
}

/** Listens for hand-overs for the lifetime of the shell (also the ones that waited for the window to start). */
export function useHandOverWiring(): void {
  const app = useApp();
  useEffect(() => {
    const client = app.core?.client.handOver;
    if (client === undefined) return;
    const sources = new Map<string, { target: string; uri: string }>();
    let taking = Promise.resolve();
    let live = true;
    let stop: (() => void) | null = null;
    const take = () => {
      taking = taking.then(() => takeHandOvers(app, sources)).catch(() => undefined);
    };
    const listen = () => {
      void client
        .subscribe(take)
        .then((off) => {
          if (live) stop = off;
          else off();
        })
        .catch((thrown: unknown) => {
          if (live) readFailed(app, thrown);
        });
    };
    retries.set(app, () => {
      if (stop === null) listen();
      else take();
    });
    listen();
    return () => {
      live = false;
      retries.delete(app);
      stop?.();
    };
  }, [app]);
}
