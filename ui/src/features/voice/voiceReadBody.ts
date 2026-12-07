/**
 * Whether a `ui/voice` body asks only for the state read. The registry calls it before the handler runs (the handler's
 * chunk loads lazily), so a read neither takes nor waits for the busy slot Stop and the other actions use.
 * Depends on: nothing. Called by: shell/useShellWiring (the route's read predicate).
 * Invariants: only an absent body, or an absent/null/"read" action, is a read; every other action (start, stop,
 * cancel, readAloud, narrateLast, settings, voiceChat...) and any malformed body stays an action.
 */
export function isVoiceRead(body: unknown): boolean {
  if (body === undefined || body === null) return true;
  if (typeof body !== "object" || Array.isArray(body)) return false;
  const action = (body as Record<string, unknown>)["action"];
  return action === undefined || action === null || action === "read";
}
