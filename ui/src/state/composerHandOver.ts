/**
 * The hand-over note of a composer box ("Send to Vibe Work"): what another program handed over, the "Not added"
 * items that stay until the person has dealt with them, and the host batches each take owns. Kept apart from `notes`
 * (cleanup and other session notices), which keep their own lifecycle; the box shows both.
 * Depends on: the composer state type, `setIn` semantics (a missing id is dropped). Called by: `composerStore.ts`
 * (state fields, actions, forget), `features/files/handOver.ts`, `Composer.tsx`.
 * Invariants:
 * - One entry per take, owning its host batches; the note, the kept items (200 shown, then "and k more") and the batch list
 *   are derived from the entries, never edited on their own.
 * - What a press of Send or Try again acts on is captured at the press (`handOverCapture`): a later take is neither
 *   cleared nor acknowledged by it. Nothing but the person's send or Try again ends an entry.
 */
import type { ComposerState } from "./composerStore";

/** Sets or (for undefined) drops one session's value, keeping the map when nothing changes. */
function setIn<T>(
  map: Readonly<Record<string, T>>,
  id: string,
  value: T | undefined,
): Record<string, T> {
  if (value !== undefined) return { ...map, [id]: value };
  if (!(id in map)) return map;
  return Object.fromEntries(Object.entries(map).filter(([key]) => key !== id));
}

/** The hand-over fields of the composer state, per session. */
export interface HandOverFields {
  /**
   * Boxes whose note says that what another program sent to Vibe Work could not be read (the note offers Try again).
   * The failure has its own version: a press captures it, and a send ends only a failure that was already there.
   */
  handOverFailed: Readonly<Record<string, HandOverFailure>>;
  /**
   * The note about what another program sent to Vibe Work, apart from `notes` (cleanup and other session notices):
   * each kind keeps its own lifecycle and the box shows both. It stays visible while a missing key owns the hint line.
   */
  handOverNotes: Readonly<Record<string, string>>;
  /**
   * The host batches whose names the hand-over note of a box carries: the app forgets them only when the person
   * deals with the note (sends the message from that box, or presses its Try again).
   */
  handOverBatches: Readonly<Record<string, readonly number[]>>;
  /** "Not added" items of a hand-over note: they stay in the note until another note replaces it or the message is sent. */
  handOverRefused: Readonly<Record<string, { items: readonly string[]; more: number }>>;
  /** What each box's hand-over note is built from: one entry per take, owning its host batches. */
  handOverEntries: Readonly<Record<string, readonly HandOverEntry[]>>;
}

/** The hand-over state of a composer that has received nothing: no notes, no failures and no entries in any box. */
export const HAND_OVER_INITIAL: HandOverFields = {
  handOverFailed: {},
  handOverNotes: {},
  handOverBatches: {},
  handOverRefused: {},
  handOverEntries: {},
};

/** Drops everything kept for sessions that were removed. */
export function forgetHandOver(s: HandOverFields, ids: readonly string[]): HandOverFields {
  let { handOverFailed, handOverNotes, handOverBatches, handOverRefused, handOverEntries } = s;
  for (const id of ids) {
    handOverFailed = setIn(handOverFailed, id, undefined);
    handOverNotes = setIn(handOverNotes, id, undefined);
    handOverBatches = setIn(handOverBatches, id, undefined);
    handOverRefused = setIn(handOverRefused, id, undefined);
    handOverEntries = setIn(handOverEntries, id, undefined);
  }
  return { handOverFailed, handOverNotes, handOverBatches, handOverRefused, handOverEntries };
}

/** A read failure shown in a box's hand-over note; `version` is never reused. */
export interface HandOverFailure {
  version: number;
  message: string;
}

/** One take's share of a box's hand-over note. */
export interface HandOverEntry {
  id: number;
  /** The host batches this entry owns (empty once Try again acknowledged them). */
  batches: readonly number[];
  added: string | null;
  refused: readonly string[];
}

/** What the person acts on when pressing Send or Try again: captured at the press, never re-read afterwards. */
export interface HandOverCapture {
  entries: readonly number[];
  batches: readonly number[];
  /** The version of the read failure shown at the press (null: none); a later failure is not it. */
  failure: number | null;
}

/** Entry ids only ever grow (they are never recycled, whatever the cap trims). */
let nextHandOverEntry = 1;
/** Failure versions only ever grow too. */
let nextHandOverFailure = 1;

/** Rebuilds a box's derived hand-over fields (note, kept items, batches) from its entries. */
function withHandOverEntries(
  s: ComposerState,
  sessionId: string,
  entries: readonly HandOverEntry[],
): ComposerState {
  const failure = s.handOverFailed[sessionId];
  if (entries.length === 0) {
    return {
      ...s,
      handOverEntries: setIn(s.handOverEntries, sessionId, undefined),
      handOverNotes: setIn(s.handOverNotes, sessionId, failure?.message),
      handOverRefused: setIn(s.handOverRefused, sessionId, undefined),
      handOverBatches: setIn(s.handOverBatches, sessionId, undefined),
    };
  }
  const items: string[] = [];
  let more = 0;
  for (const item of new Set(entries.flatMap((entry) => entry.refused))) {
    if (items.length < MAX_NOT_ADDED) items.push(item);
    else more += 1;
  }
  const kept = { items, more };
  // The "Added" line is the newest take's; the "Not added" items of every entry stay. A read failure comes first.
  const note =
    failure === undefined
      ? [
          entries[entries.length - 1]?.added ?? null,
          items.length > 0 ? notAddedPart(kept).trim() : null,
        ]
          .filter((part) => part !== null)
          .join(" ")
      : failure.message + notAddedPart(kept);
  const batches = [...new Set(entries.flatMap((entry) => entry.batches))];
  return {
    ...s,
    handOverEntries: setIn(s.handOverEntries, sessionId, entries),
    handOverNotes: setIn(s.handOverNotes, sessionId, note),
    handOverRefused: setIn(s.handOverRefused, sessionId, items.length > 0 ? kept : undefined),
    handOverBatches: setIn(s.handOverBatches, sessionId, batches.length > 0 ? batches : undefined),
  };
}

/** Most "Not added" items one box keeps; the rest are counted ("and 3 more"). */
const MAX_NOT_ADDED = 200;

/** " Not added: a · b · and 3 more" for the kept items of a hand-over note (empty for none). */
function notAddedPart(kept: { items: readonly string[]; more: number } | undefined): string {
  if (kept === undefined || kept.items.length === 0) return "";
  const tail = kept.more > 0 ? [`and ${String(kept.more)} more`] : [];
  return ` Not added: ${[...kept.items, ...tail].join(" · ")}`;
}

/** The store methods the composer store spreads into its own. */
export function createHandOverActions(store: {
  get(): ComposerState;
  set(update: (s: ComposerState) => ComposerState): void;
}) {
  return {
    /** What another program sent to Vibe Work could not be read: the note says so and offers Try again. */
    handOverReadFailed(sessionId: string, message: string): void {
      store.set((s) =>
        withHandOverEntries(
          {
            ...s,
            handOverFailed: setIn(s.handOverFailed, sessionId, {
              version: nextHandOverFailure++,
              message,
            }),
          },
          sessionId,
          s.handOverEntries[sessionId] ?? [],
        ),
      );
    },
    /**
     * What was added and not added from another program's hand-over: shown even while a missing key owns the hint.
     * Each call adds one entry owned by its host `batches` (never merged into another); earlier entries stay beside it, so a later hand-over never
     * hides an older warning. The note, the "Not added" items (200 shown, then "and k more") and the batch list are derived from
     * the entries.
     */
    handOverNote(
      sessionId: string,
      added: string | null,
      refused: readonly string[],
      batches: readonly number[] = [],
    ): void {
      if (added === null && refused.length === 0) return;
      store.set((s) => {
        const entries = [...(s.handOverEntries[sessionId] ?? [])];
        entries.push({
          id: nextHandOverEntry++,
          batches: [...batches],
          added,
          refused: [...refused],
        });
        // A take that succeeded supersedes an earlier read failure.
        return withHandOverEntries(
          { ...s, handOverFailed: setIn(s.handOverFailed, sessionId, undefined) },
          sessionId,
          entries,
        );
      });
    },
    /**
     * What the person is acting on right now: the entries (and the host batches they own) the box's note carries at
     * this moment. A hand-over that arrives later is not in it, so it is neither cleared nor acknowledged by it.
     */
    handOverCapture(sessionId: string): HandOverCapture {
      const state = store.get();
      const entries = state.handOverEntries[sessionId] ?? [];
      return {
        entries: entries.map((entry) => entry.id),
        batches: [...new Set(entries.flatMap((entry) => entry.batches))],
        failure: state.handOverFailed[sessionId]?.version ?? null,
      };
    },
    /** The person's message was sent: the captured entries (and only they) leave the note; later entries stay. */
    handOverRelease(sessionId: string, captured: HandOverCapture): void {
      store.set((s) => {
        const entries = (s.handOverEntries[sessionId] ?? []).filter(
          (entry) => !captured.entries.includes(entry.id),
        );
        // The failure goes only if it is the very one the press saw; a failure posted after the press keeps its Try again.
        const failure = s.handOverFailed[sessionId];
        const sameFailure = failure !== undefined && failure.version === captured.failure;
        return withHandOverEntries(
          sameFailure ? { ...s, handOverFailed: setIn(s.handOverFailed, sessionId, undefined) } : s,
          sessionId,
          entries,
        );
      });
    },
    /** Try again was pressed: the captured entries keep their text but no longer carry host batches. */
    handOverAcknowledged(sessionId: string, captured: HandOverCapture): void {
      store.set((s) =>
        withHandOverEntries(
          s,
          sessionId,
          (s.handOverEntries[sessionId] ?? []).map((entry) =>
            captured.entries.includes(entry.id) ? { ...entry, batches: [] } : entry,
          ),
        ),
      );
    },
  };
}
