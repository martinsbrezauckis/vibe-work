/**
 * The one wording for a background read that failed: what could not be read, why, and "Try again". A screen that
 * shows it keeps the last good value it had and puts a Try again button beside the line (`ACT_TRY_AGAIN`).
 * Depends on: protocol/client types. Called by: updates, secretScan, keyStore, composerSession, handOver.
 */
import { toCallError } from "../protocol/client/types";

/** "Could not read your saved keys: Vibe Work could not reach the key service. Try again." */
export function readFailedText(what: string, thrown: unknown): string {
  const reason = toCallError(thrown).error.message.replace(/\.$/, "");
  return `Could not read ${what}: ${reason}. Try again.`;
}
