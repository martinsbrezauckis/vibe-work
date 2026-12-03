import { withDraft } from "../features/composer/model/drafts";
import type { ComposerState } from "./composerStore";

/** Track queue-edit operations already restored for one chat to avoid duplicate drafts. */
export type RestoredQueueEdit = Set<string>;

function setIn<T>(
  map: Readonly<Record<string, T>>,
  id: string,
  value: T | undefined,
): Record<string, T> {
  if (value !== undefined) return { ...map, [id]: value };
  if (!(id in map)) return map;
  return Object.fromEntries(Object.entries(map).filter(([key]) => key !== id));
}

/** Restore literal queued text without taking another caller's editor. */
export function restoreQueueEdit(
  s: ComposerState,
  restoredQueueEdits: Map<string, RestoredQueueEdit>,
  sessionId: string,
  text: string,
  queueItemId?: string,
  options?: { by?: "debug-api" | "user"; keepEditor?: boolean; operation?: string },
): ComposerState {
  const draft = s.drafts[sessionId] ?? "";
  const operation = options?.operation;
  const previous = restoredQueueEdits.get(sessionId);
  if (operation !== undefined && previous?.has(operation))
    return {
      ...s,
      draftBy:
        options?.by === "debug-api" && text !== ""
          ? setIn(s.draftBy, sessionId, "debug-api")
          : s.draftBy,
      editingBySession:
        !options?.keepEditor && s.editingBySession[sessionId]?.queueItemId === queueItemId
          ? setIn(s.editingBySession, sessionId, undefined)
          : s.editingBySession,
    };
  const restored = draft === "" ? text : `${draft}\n\n${text}`;
  const edit = s.editingBySession[sessionId];
  const fromApi =
    text !== "" &&
    (options?.by === "debug-api" ||
      (options?.by === undefined &&
        edit?.by === "debug-api" &&
        (queueItemId === undefined || edit.queueItemId === queueItemId)));
  if (operation !== undefined) {
    const operations = previous ?? new Set<string>();
    operations.add(operation);
    restoredQueueEdits.set(sessionId, operations);
  }
  return {
    ...s,
    drafts: withDraft(s.drafts, sessionId, restored),
    literal: setIn(s.literal, sessionId, true),
    draftBy: setIn(
      s.draftBy,
      sessionId,
      restored !== "" && (s.draftBy[sessionId] === "debug-api" || fromApi)
        ? "debug-api"
        : undefined,
    ),
    editingBySession:
      !options?.keepEditor &&
      (queueItemId === undefined || s.editingBySession[sessionId]?.queueItemId === queueItemId)
        ? setIn(s.editingBySession, sessionId, undefined)
        : s.editingBySession,
  };
}
