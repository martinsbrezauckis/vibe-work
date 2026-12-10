/**
 * The one line a closed step shows when a background command could not start: "Could not start: <reason>", with the
 * same reason text the opened step shows (`EffectView.error`), made short. The opened step keeps its own body.
 * Depends on: model/entries (the effect view). Called by: rows/StepItem.
 */
import type { EffectView } from "./entries";

/** The app tool that starts a background command; its failures name why the command did not start. */
const START_TOOL = "mcp_vw.process_start";
/** The reason is cut to about this many characters so the line stays one line. */
const LIMIT = 120;

/** The closed step's line for a failed start, or `null` for any other step or when no reason was given. */
export function startFailureLine(view: EffectView): string | null {
  if (view.toolName !== START_TOOL || view.status !== "failed" || view.error === null) return null;
  const reason = view.error.replace(/\s+/g, " ").trim();
  // Without a message the view falls back to the status word, which says nothing about why.
  if (reason === "" || reason === view.status) return null;
  const short = reason.length > LIMIT ? `${reason.slice(0, LIMIT - 1).trimEnd()}…` : reason;
  return `Could not start: ${short}`;
}
