/**
 * The diagram each chat has opened in the larger view (Diagram tab): its Mermaid source, kept as a copy so the tab still
 * shows it after the message scrolls away, is undone or the chat continues. Not saved: after a restart the tab is gone
 * and the person opens the diagram again from the chat. Closing the tab keeps the copy; it goes when another diagram
 * replaces it, the chat is deleted, or the app closes. At most 8000 characters per chat (the drawing limit).
 * Depends on: createStore, prune. Called by: features/diagram (open, register, tab, route), tests.
 */
import { createStore } from "./createStore";
import { pruneSessions } from "./prune";

interface DiagramState {
  /** Session id to the source opened in that chat. */
  sources: Readonly<Record<string, string>>;
}

/** The drawing code's own source limit; a longer text is never kept (it could not have been drawn). */
const MAX_SOURCE_CHARS = 8000;

/** Creates the store; the app uses the one below. */
export function createDiagramStore() {
  const store = createStore<DiagramState>({ sources: {} });
  return {
    store,
    /** Opens `source` in the chat `sessionId`, replacing what that chat had open. */
    open(sessionId: string, source: string): void {
      if (source === "" || source.length > MAX_SOURCE_CHARS) return;
      store.set((s) =>
        s.sources[sessionId] === source ? s : { sources: { ...s.sources, [sessionId]: source } },
      );
    },
    /** The source this chat has open, or null. */
    sourceOf(sessionId: string): string | null {
      return store.get().sources[sessionId] ?? null;
    },
    /** Forgets the chats that were deleted. */
    drop(ids: readonly string[]): void {
      store.set((s) => pruneSessions(s, ["sources"], ids));
    },
    /** Forgets everything (tests). */
    reset(): void {
      store.set({ sources: {} });
    },
  };
}

/** The store of the running app. */
export const diagramStore = createDiagramStore();
