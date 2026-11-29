/** Validates the branch card used by the core's prepared checks/review text. Called by the Git controller. */
import type { GitResult } from "../protocol/core";

/** Prime the core cache on the user's action; never prepare a PR different from the button's card. */
export async function refreshPreparedPr(
  read: () => Promise<GitResult>,
  expectedNumber: number | null,
): Promise<void> {
  const result = await read();
  if (result.kind !== "prStatus" || result.status.card === null)
    throw new Error("no pull request is known for this branch yet");
  if (expectedNumber !== null && result.status.card.number !== expectedNumber)
    throw new Error("The pull request changed. Refresh it and try again.");
}
