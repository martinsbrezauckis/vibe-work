/**
 * What a drawn diagram may ask of the window around it, without importing a feature: the chat's way to open a
 * diagram in the larger view (a React context, null where there is none: the Skills page, the New chat screen), and
 * the Fit or Full size choice per diagram source, kept in memory while the app runs.
 * Why a map: the chat list removes rows far out of view and their state with them; a small map keyed by the source
 * brings the choice back (at most 200 entries, the oldest out first; two identical diagrams share a choice).
 * Depends on: react. Called by: MermaidBlock, the Diagram tab, the transcript and the File tab (providers), tests.
 */
import { createContext, useContext } from "react";

/** How a diagram is shown in the chat: today's automatic size, the whole drawing, or one drawing unit per pixel. */
export type DiagramSize = "auto" | "fit" | "full";

/** Opens `source` in the larger view of this chat; null when the place has none. */
export const DiagramViewContext = createContext<((source: string) => void) | null>(null);

/** The opener of the surrounding chat, or null. */
export function useDiagramOpener(): ((source: string) => void) | null {
  return useContext(DiagramViewContext);
}

const MAX_CHOICES = 200;
const choices = new Map<string, Exclude<DiagramSize, "auto">>();

/** The size the person chose for this source; "auto" when none. */
export function sizeChoice(source: string): DiagramSize {
  return choices.get(source) ?? "auto";
}

/** Remembers a choice (a fresh one is the newest); beyond 200 sources the oldest is forgotten. */
export function rememberSizeChoice(source: string, size: DiagramSize): void {
  choices.delete(source);
  if (size === "auto") return;
  choices.set(source, size);
  if (choices.size > MAX_CHOICES) {
    const oldest = choices.keys().next().value;
    if (oldest !== undefined) choices.delete(oldest);
  }
}

/** Forgets every choice (tests). */
export function forgetSizeChoices(): void {
  choices.clear();
}
