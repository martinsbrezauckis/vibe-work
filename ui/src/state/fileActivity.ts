/** Marks open file tabs after a completed Vibe write. Uses existing history accessors; called by the file workspace. No buffer or disk content is changed. */
import type { CoreEvent } from "../protocol/core";
import type { CoreController } from "./coreStore";
import type { FileWorkspace } from "./fileWorkspace";
import { absoluteFilePath } from "../features/files/model/context";
import {
  arr,
  entryId,
  inputOf,
  kindOf,
  obj,
  type Obj,
  outputOf,
  statusOf,
  str,
} from "../features/transcript/model/entries";

/**
 * Creates the core event handler that calls `mark` for each open tab, in any session, showing a file a completed Vibe
 * edit or write just changed. Each write counts once. A write that a loaded snapshot already shows completed is not
 * marked (old history), except one this window saw start: a snapshot taken between the write's start and the event
 * that completes it carries the completion, and the event is then covered by the snapshot.
 */
export function createFileActivity(
  core: CoreController,
  sessions: () => Readonly<Record<string, FileWorkspace>>,
  mark: (session: string, file: string) => void,
): (event: CoreEvent) => void {
  const seen = new Set<string>();
  /** Writes this window saw start and not yet complete, by token. */
  const started = new Set<string>();
  const normalize = (path: string) => path.replaceAll("\\", "/");
  const isWrite = (entry: Obj) => ["file_edit", "file_write"].includes(kindOf(entry));
  /** Marks the open tabs that show the file `entry` wrote (once per entry). */
  const markWrite = (sessionId: string, entry: Obj) => {
    const token = `${sessionId}\u0000${entryId(entry)}`;
    if (seen.has(token)) return;
    seen.add(token);
    started.delete(token);
    const input = inputOf(entry);
    const output = outputOf(entry);
    const path = str(output?.["filePath"]) ?? str(output?.["file"]) ?? str(input?.["filePath"]);
    const cwd = core.store.get().sessions[sessionId]?.session["cwd"];
    if (path === null || typeof cwd !== "string") return;
    const absolute = normalize(absoluteFilePath(path, cwd));
    for (const [session, view] of Object.entries(sessions())) {
      const folder = core.store.get().sessions[session]?.session["cwd"];
      if (typeof folder !== "string") continue;
      for (const [file, doc] of Object.entries(view.documents))
        if (
          doc.saved === undefined &&
          normalize(absoluteFilePath(doc.shown.display, folder)) === absolute
        )
          mark(session, file);
    }
  };
  return (event) => {
    if (event.type === "snapshot") {
      const history = arr(obj(event.snapshot.state)?.["history"]);
      for (const item of history) {
        const entry = obj(item);
        if (entry && statusOf(entry) === "completed" && isWrite(entry)) {
          const token = `${event.snapshot.sessionId}\u0000${entryId(entry)}`;
          if (started.has(token)) markWrite(event.snapshot.sessionId, entry);
          else seen.add(token);
        }
      }
      return;
    }
    if (
      event.type !== "change" ||
      (event.change.kind !== "entryUpserted" && event.change.kind !== "entryPatched")
    )
      return;
    const change = event.change;
    const history = arr(core.store.get().sessions[change.sessionId]?.state?.["history"]);
    const entry =
      change.kind === "entryUpserted"
        ? obj(change.entry)
        : history.map(obj).find((e) => e && entryId(e) === change.entryId);
    if (!entry || !isWrite(entry)) return;
    if (statusOf(entry) !== "completed") {
      started.add(`${change.sessionId}\u0000${entryId(entry)}`);
      return;
    }
    markWrite(change.sessionId, entry);
  };
}
