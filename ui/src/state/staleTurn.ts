/** Known cut-off turns are evidence; only the turn currently shown has an effective mark. */
import { runningTurnId } from "../features/composer/model/session";
import type { SessionEntry } from "./sessionSummary";

/** Mark the displayed turn as stale only when it is among the known cut-off turns. */
export function withEffectiveMark(entry: SessionEntry): SessionEntry {
  const shown = runningTurnId(entry.state, entry.session);
  const marked = shown !== null && entry.deadTurns?.includes(shown) === true ? shown : undefined;
  if (entry.staleTurn === marked) return entry;
  const next = { ...entry };
  if (marked === undefined) delete next.staleTurn;
  else next.staleTurn = marked;
  return next;
}

/** Merge newly cut-off turn IDs into the chat and refresh its displayed stale mark. */
export function withDeadTurns(entry: SessionEntry, ids: readonly string[]): SessionEntry {
  if (ids.length === 0) return withEffectiveMark(entry);
  return withEffectiveMark({
    ...entry,
    deadTurns: [...new Set([...(entry.deadTurns ?? []), ...ids])],
  });
}
