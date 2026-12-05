/**
 * The UI's model of the core: server status, the Debug API flag and the sessions, plus the pure
 * reducer that folds `CoreEvent`s and command results into it (Rust owns the session,
 * the UI owns the screen, components read this model only).
 * Depends on: protocol/core types, sessionChanges, sessionSummary, composer/model/session. Called by: coreStore.
 * Invariants: reducers are pure; a server that runs again marks the running turns read from the old one
 * (`SessionEntry.staleTurn`); a newer `snapshot` replaces Vibe state, retaining local warning notices; a change for an unknown
 * session is ignored (and reported by `needsRefresh`); `lagged` keeps the model and waits for the
 * fresh snapshots that follow it by the subscription's rule.
 */
import type {
  Ask,
  AskRecord,
  ChromeControlView,
  CommandResult,
  CoreError,
  CoreEvent,
  CoreStatus,
  DebugApiFlag,
  GrantOffer,
  JsonValue,
  Origin,
  RateLimitsView,
  ServerStatus,
  SessionGrant,
  SessionRowView,
  SessionSnapshot,
} from "../protocol/core";
import { runningTurnId } from "../features/composer/model/session";
import { applyChange } from "./sessionChanges";
import { type IndexState, initialIndex, mergeRows } from "./sessionIndex";
import type { SessionEntry, StuckMap } from "./sessionSummary";
import { withDeadTurns, withEffectiveMark } from "./staleTurn";
import { retryOfState, withRetryNotice, withoutRetry } from "./turnRetry";
import { keepRuntimeWarnings, withRuntimeWarning, withoutConfigWarnings } from "./runtimeWarnings";

/** What the status bar and header say about the Vibe server. */
type ServerView =
  | { phase: "connecting" }
  | { phase: "unavailable"; reason: string }
  | { phase: "waitingForVault"; reason: string }
  | { phase: "starting" }
  | { phase: "notInstalled"; reason: string }
  // `generation` counts the server's starts; only a state built by hand (a test) lacks it.
  | { phase: "running"; name: string; version: string; generation?: number }
  | { phase: "restarting"; attempt: number; retryInMs: number }
  | { phase: "dead"; reason: string }
  | { phase: "stopped" };

/** The whole core model. */
export interface CoreState {
  /** The open question for the person's Git name and email (`gitIdentityAsked`), kept so a dialog made later shows it. */
  identityAsk: { askId: string; sessionId: string } | null;
  /** Open permissions and the newest terminal receipts from the shared core service. */
  asks: Readonly<Record<string, Ask>>;
  askRecords: Readonly<Record<string, AskRecord>>;
  /**
   * The "Allow for this session" answers Vibe Work keeps, and what the session answer of each open card
   * would keep (its covers line). Replaced whole by each `askGrants` event or result.
   */
  askGrants: AskGrantsView;
  /** Settings › Browser › Your Chrome as the core last said (`chromeControl` event or result); `null` before. */
  chromeControl: ChromeControlView | null;
  server: ServerView;
  /** Last observed running generation, retained through window-local command errors. */
  lastRunningGeneration?: number;
  debugApi: DebugApiFlag;
  /** Vibe Work's version as the core reports it (`status`); `null` until the first status arrives. */
  appVersion: string | null;
  sessions: Readonly<Record<string, SessionEntry>>;
  /** Paging state of the session index (`sessionIndex.ts`). */
  index: IndexState;
  /** Session ids whose patch failed or whose events had a gap: a re-read is due. */
  needsRefresh: readonly string[];
  /** The event stream reported it fell behind (cleared by the next snapshot). */
  lagged: boolean;
  /** Sessions Vibe could not reopen after a restart; the session remains in the list. */
  stuck: StuckMap;
  /** Sessions another process holds: session id -> its pid. Read-only here. */
  held: Readonly<Record<string, number>>;
  /** Whether a foreign holder is another app window or the terminal. */
  heldKind: Readonly<Record<string, string>>;
  /** Chats whose browser the person paused (`pausedTools` events): chat id -> whether an agent call waits. */
  pausedBrowser: Readonly<Record<string, boolean>>;
  /** Which client answered a callback through the core, by callback id (the audit row). */
  answeredBy: Readonly<Record<string, Origin>>;
  /**
   * The latest per-minute rate-limit headroom a Mistral answer reported through the model proxy,
   * or `null` until one did. Use `state/account.ts` `rateLimitsFresh` before showing
   * it as current.
   */
  rateLimits: RateLimitsView | null;
  /**
   * Open cards of subagents, by callback id. A subagent's card names its child session, whose state is not
   * loaded (it has no channel of its own), so the parent's transcript shows it (`subagentCardsOf`). Added by a
   * `callbackOpened` that carries `subagent`, removed by `callbackAnswered`.
   */
  subagentCards: Readonly<Record<string, SubagentCardEntry>>;
}

/** The session grants and the open cards' grant offers (`askGrants`). */
interface AskGrantsView {
  grants: readonly SessionGrant[];
  offers: readonly GrantOffer[];
}

/** One subagent's open card: the child session to answer for, its parent, Vibe's callback entry. */
export interface SubagentCardEntry {
  sessionId: string;
  parentSessionId: string;
  entry: JsonValue;
}

/** The state before anything has arrived. */
export const initialCore: CoreState = {
  identityAsk: null,
  asks: {},
  askRecords: {},
  askGrants: { grants: [], offers: [] },
  chromeControl: null,
  server: { phase: "connecting" },
  debugApi: { enabled: false, reason: "off" },
  appVersion: null,
  sessions: {},
  index: initialIndex,
  needsRefresh: [],
  lagged: false,
  stuck: {},
  held: {},
  heldKind: {},
  pausedBrowser: {},
  answeredBy: {},
  subagentCards: {},
  rateLimits: null,
};

/** Maps the core's server status to the view model. */
function serverView(status: ServerStatus): ServerView {
  switch (status.state) {
    case "waitingForVault":
      return { phase: "waitingForVault", reason: status.reason };
    case "starting":
      return { phase: "starting" };
    case "notInstalled":
      return { phase: "notInstalled", reason: status.reason };
    case "running":
      return {
        phase: "running",
        name: status.serverName,
        version: status.serverVersion,
        generation: status.generation,
      };
    case "restarting":
      return { phase: "restarting", attempt: status.attempt, retryInMs: status.retryInMs };
    case "dead":
      return { phase: "dead", reason: status.reason };
    case "stopped":
      return { phase: "stopped" };
  }
}

/**
 * Folds a server status. A turn is marked only when its producer generation is known and older than the
 * running server. Status delivery and untagged reads cannot establish a turn's provenance.
 */
function withServer(state: CoreState, status: ServerStatus): CoreState {
  const server = serverView(status);
  if (
    server.phase === "running" &&
    server.generation !== undefined &&
    state.lastRunningGeneration !== undefined &&
    server.generation < state.lastRunningGeneration
  )
    return state;
  const next =
    server.phase === "running" && server.generation !== undefined
      ? { ...state, server, lastRunningGeneration: server.generation }
      : { ...state, server };
  if (server.phase !== "running" || server.generation === undefined) return next;
  const sessions = Object.fromEntries(
    Object.entries(state.sessions).map(([id, entry]) => [
      id,
      withSourceMark(entry, server.generation),
    ]),
  );
  return { ...next, sessions };
}

function entryFromSnapshot(
  snapshot: SessionSnapshot,
  previous: SessionEntry | undefined,
  cards: CoreState["subagentCards"],
): SessionEntry {
  const state = snapshot.state;
  const object = typeof state === "object" && state !== null && !Array.isArray(state) ? state : {};
  const session = object["session"];
  const accessMode = snapshot.accessMode ?? previous?.accessMode;
  const generation = snapshot.generation ?? previous?.generation;
  const retry = retryOfState(object);
  return withDeadTurns(
    {
      id: snapshot.sessionId,
      session:
        typeof session === "object" && session !== null && !Array.isArray(session) ? session : {},
      state: keepRuntimeWarnings(object, previous),
      localOnly: snapshot.localOnly,
      ...(generation === undefined ? {} : { generation }),
      ...(previous?.ownedByParent === undefined ? {} : { ownedByParent: previous.ownedByParent }),
      ...(accessMode === undefined ? {} : { accessMode }),
      openCallbackIds: previous?.openCallbackIds ?? [],
      childCallbackIds: Object.entries(cards)
        .filter(([, card]) => card.parentSessionId === snapshot.sessionId)
        .map(([id]) => id),
      // A snapshot carries no runtime: keep the last one.
      ...(previous?.runtime === undefined ? {} : { runtime: previous.runtime }),
      ...(retry === undefined ? {} : { retry }),
      ...(previous?.deadTurns === undefined ? {} : { deadTurns: previous.deadTurns }),
      turnGenerations: { ...snapshot.turnGenerations, ...previous?.turnGenerations },
    },
    snapshot.interruptedTurns,
  );
}

function withSourceMark(entry: SessionEntry, generation: number | undefined): SessionEntry {
  if (generation === undefined || entry.state === null) return entry;
  const turn = runningTurnId(entry.state, entry.session);
  const origin = turn === null ? undefined : entry.turnGenerations?.[turn];
  return turn !== null && origin !== undefined && origin < generation
    ? withDeadTurns(entry, [turn])
    : entry;
}

function withSession(state: CoreState, entry: SessionEntry): CoreState {
  return {
    ...state,
    sessions: { ...state.sessions, [entry.id]: withSourceMark(entry, state.lastRunningGeneration) },
  };
}

function without(sessions: CoreState["sessions"], id: string): CoreState["sessions"] {
  return Object.fromEntries(Object.entries(sessions).filter(([key]) => key !== id));
}

/** Open callback events carry ownership; a child's status can name only one of several waiting cards. */
function withChildCards(state: CoreState, cards: CoreState["subagentCards"]): CoreState {
  return {
    ...state,
    subagentCards: cards,
    sessions: Object.fromEntries(
      Object.entries(state.sessions).map(([id, entry]) => [
        id,
        {
          ...entry,
          childCallbackIds: Object.entries(cards)
            .filter(([, card]) => card.parentSessionId === id)
            .map(([key]) => key),
        },
      ]),
    ),
  };
}

/** Folds one core event into the model. */
export function applyEvent(state: CoreState, event: CoreEvent): CoreState {
  switch (event.type) {
    case "feedback":
      return state;
    case "askOpened":
      return { ...state, asks: { ...state.asks, [event.ask.id]: event.ask } };
    case "askClosed": {
      const asks = Object.fromEntries(
        Object.entries(state.asks).filter(([id]) => id !== event.record.ask.id),
      );
      const records = Object.values(state.askRecords).filter(
        (r) => r.ask.id !== event.record.ask.id,
      );
      return {
        ...withChildCards(
          state,
          Object.fromEntries(
            Object.entries(state.subagentCards).filter(
              ([id]) => `callback:${id}` !== event.record.ask.id,
            ),
          ),
        ),
        asks,
        askRecords: Object.fromEntries(
          [...records, event.record].slice(-500).map((r) => [r.ask.id, r]),
        ),
      };
    }

    // The session grants Vibe Work keeps ("Allow for this session") and the open cards' offers: the session's
    // grants chip, its list, the Allowed without asking page and each card's covers line read them.
    case "askGrants":
      return { ...state, askGrants: { grants: event.grants, offers: event.offers } };

    case "chromeControl":
      return { ...state, chromeControl: event.view };
    case "protectedChange": {
      const p = event.proposal;
      const entry = state.sessions[p.sessionId];
      if (entry?.state === null || entry === undefined) return state;
      const history = Array.isArray(entry.state["history"]) ? entry.state["history"] : [];
      const item = {
        id: `protected:${p.id}`,
        type: "protected_change",
        createdAt: p.createdAtMs,
        turnId: p.turnId ?? null,
        proposal: p,
      } as unknown as JsonValue;
      const id = `protected:${p.id}`;
      const at = history.findIndex(
        (e) => typeof e === "object" && e !== null && !Array.isArray(e) && e["id"] === id,
      );
      const next = at < 0 ? [...history, item] : history.map((e, i) => (i === at ? item : e));
      return withSession(state, { ...entry, state: { ...entry.state, history: next } });
    }
    case "snapshot": {
      const currentGeneration = state.sessions[event.snapshot.sessionId]?.generation;
      if (
        event.snapshot.generation !== undefined &&
        ((currentGeneration !== undefined && event.snapshot.generation < currentGeneration) ||
          (state.lastRunningGeneration !== undefined &&
            event.snapshot.generation < state.lastRunningGeneration))
      )
        return state;
      // A background page can reach the event stream before the original open/read reply reaches the window.
      // Local versions also order authoritative replacements; Vibe event IDs can reset on resume.
      const next = event.snapshot.state;
      const version =
        typeof next === "object" && next !== null && !Array.isArray(next)
          ? next["historyVersion"]
          : undefined;
      const previous = state.sessions[event.snapshot.sessionId]?.state?.["historyVersion"];
      if (typeof version === "number" && typeof previous === "number" && version < previous)
        return state;
      return {
        ...withSession(
          state,
          entryFromSnapshot(
            event.snapshot,
            state.sessions[event.snapshot.sessionId],
            state.subagentCards,
          ),
        ),
        lagged: false,
        needsRefresh: event.snapshot.resyncPending
          ? [...new Set([...state.needsRefresh, event.snapshot.sessionId])]
          : state.needsRefresh.filter((id) => id !== event.snapshot.sessionId),
      };
    }
    case "change": {
      const change = event.change;
      const currentGeneration =
        change.sessionId === null ? undefined : state.sessions[change.sessionId]?.generation;
      if (
        event.generation !== undefined &&
        currentGeneration !== undefined &&
        event.generation < currentGeneration
      )
        return state;
      if (change.kind === "notice") {
        const target = change.sessionId === null ? undefined : state.sessions[change.sessionId];
        if (target === undefined) return state;
        if (change.method === "turn/retrying")
          return withSession(state, withRetryNotice(target, change.params));
        if (change.method !== "warning") return state;
        const next = withRuntimeWarning(target, change.params, event.generation);
        return next === target ? state : withSession(state, next);
      }
      if (change.kind === "removed")
        return { ...state, sessions: without(state.sessions, change.sessionId) };
      const entry = state.sessions[change.sessionId];
      if (entry === undefined) return state;
      const applied = applyChange(entry, change);
      // Boundary terminal changes intentionally carry the old producer. They may clear the old
      // turn, but must not establish a running target after a newer server has been observed.
      if (
        event.generation !== undefined &&
        state.lastRunningGeneration !== undefined &&
        event.generation < state.lastRunningGeneration &&
        ((change.kind === "sessionPatched" &&
          runningTurnId(applied.entry.state, applied.entry.session) !== null) ||
          (change.kind === "turnUpserted" &&
            typeof change.turn === "object" &&
            change.turn !== null &&
            !Array.isArray(change.turn) &&
            change.turn["status"] === "in_progress"))
      )
        return state;
      if (event.generation !== undefined)
        applied.entry = { ...applied.entry, generation: event.generation };
      if (
        change.kind === "turnUpserted" &&
        typeof change.turn === "object" &&
        change.turn !== null &&
        !Array.isArray(change.turn)
      ) {
        const id = change.turn["id"];
        if (typeof id === "string") {
          if (
            change.turn["status"] === "in_progress" &&
            event.generation !== undefined &&
            applied.entry.turnGenerations?.[id] === undefined
          )
            applied.entry = {
              ...applied.entry,
              turnGenerations: { ...applied.entry.turnGenerations, [id]: event.generation },
            };
          if (change.turn["status"] === "interrupted")
            applied.entry = withDeadTurns(applied.entry, [id]);
        }
      }
      if (change.kind === "runtimeUpdated") applied.entry = withoutConfigWarnings(applied.entry);
      applied.entry = withEffectiveMark(applied.entry);
      // The turn moved on: its retry, if any, is over.
      const moved =
        change.kind === "entryUpserted" ||
        change.kind === "entryPatched" ||
        change.kind === "turnUpserted";
      const next = withSession(state, moved ? withoutRetry(applied.entry) : applied.entry);
      return applied.ok
        ? next
        : { ...next, needsRefresh: [...new Set([...state.needsRefresh, entry.id])] };
    }
    case "lagged":
      return { ...state, lagged: true };
    case "server":
      return withServer(state, event.status);
    case "debugApi":
      return { ...state, debugApi: event.flag };
    case "sessionStuck": {
      const stuck = Object.fromEntries(
        Object.entries(state.stuck).filter(([id]) => id !== event.sessionId),
      );
      if (event.stuck) stuck[event.sessionId] = event.continuedIn;
      return { ...state, stuck };
    }
    case "pausedTools": {
      const pausedBrowser = Object.fromEntries(
        Object.entries(state.pausedBrowser).filter(([id]) => id !== event.view.sessionId),
      );
      const browser = event.view.paused.find((tool) => tool.tool === "browser");
      if (browser !== undefined) pausedBrowser[event.view.sessionId] = browser.waiting;
      return { ...state, pausedBrowser };
    }
    case "sessionHolder": {
      const held = Object.fromEntries(
        Object.entries(state.held).filter(([id]) => id !== event.sessionId),
      );
      if (event.holderPid !== null) held[event.sessionId] = event.holderPid;
      const heldKind = Object.fromEntries(
        Object.entries(state.heldKind).filter(([id]) => id !== event.sessionId),
      );
      if (event.holderPid !== null) heldKind[event.sessionId] = event.holderKind ?? "window";
      return { ...state, held, heldKind };
    }
    case "callbackAnswered": {
      const subagentCards = Object.fromEntries(
        Object.entries(state.subagentCards).filter(([id]) => id !== event.callbackId),
      );
      return {
        ...withChildCards(state, subagentCards),
        answeredBy: { ...state.answeredBy, [event.callbackId]: event.origin },
      };
    }
    case "callbackOpened":
      if (event.subagent === undefined) return state;
      return withChildCards(state, {
        ...state.subagentCards,
        [event.callbackId]: {
          sessionId: event.sessionId,
          parentSessionId: event.subagent.parentSessionId,
          entry: event.subagent.entry,
        },
      });
    // Terminals have their own store (features/terminal), fed through `CoreController.listen`.
    // The setup and unlock UI handles key and vault events (`keyNeeded`, `keyStatusChanged`).
    // The Changes tab follows `changesUpdated` itself (features/changes/store.ts).
    // Documents (`state/documents.ts`), preview and Pages each have stores fed through `listen`.
    // The connectors store follows sign-ins (`state/connectorSignIn.ts`); the marketplace store
    // follows `marketInstall` (`state/market.ts`). The project groups store follows
    // `projectsChanged` (`state/projectGroups.ts`); Settings › Project secrets follows
    // `secretsChanged` itself, Settings › Knowledge base follows `knowledgeChanged`
    // (`state/useKnowledge.ts`). The Vibe install has its own store (`state/vibeInstall.ts`).
    case "rateLimits":
      return { ...state, rateLimits: event.limits };
    case "gitIdentityAsked":
      return { ...state, identityAsk: { askId: event.askId, sessionId: event.sessionId } };
    case "gitIdentityAskClosed":
      return state.identityAsk?.askId === event.askId ? { ...state, identityAsk: null } : state;
    case "refused":
    case "alert":
    case "repairAlert":
    case "terminal":
    case "keyNeeded":
    case "keyStatusChanged":
    case "vibeInstall":
    case "documentsAdded":
    case "documentChanged":
    case "changesUpdated":
    case "previewChanged":
    case "previewShowRequested":
    case "browserChanged":
    case "pagesChanged":
    case "pageMenu":
    case "blockedPagePress":
    case "filesChanged":
    case "lineCommentsChanged":
    case "projectsChanged":
    case "worktreesChanged":
    case "gitBrowserChanged":
    case "githubReads":
    case "keepAwake":
    case "secretScan":
    case "secretsChanged":
    case "knowledgeChanged":
    case "guardRefused":
    case "readAloud":
    case "panelRead":
    case "queueReturned":
    case "dictation":
    case "connectorSignIn":
    case "marketInstall":
      return state;
  }
}

/**
 * Open cards for owned children. Status names at most one callback and can lag behind open/closed events;
 * callbackAnswered or askClosed retires each card independently, including Stop and deadline expiry.
 */
export function subagentCardsOf(
  cards: CoreState["subagentCards"],
  parentSessionId: string,
  childSessions: JsonValue | undefined,
): readonly (SubagentCardEntry & { callbackId: string })[] {
  const rows = Array.isArray(childSessions) ? childSessions : [];
  const children = new Set(
    rows.flatMap((row) =>
      row !== null && typeof row === "object" && !Array.isArray(row)
        ? [row["id"] ?? row["sessionId"]]
        : [],
    ),
  );
  return Object.entries(cards)
    .filter(([, card]) => card.parentSessionId === parentSessionId && children.has(card.sessionId))
    .map(([callbackId, card]) => ({ ...card, callbackId }));
}

/** Folds a `status` command result (startup and reconnect) into the model. */
export function applyStatus(state: CoreState, status: CoreStatus): CoreState {
  const stuck: Record<string, string | null> = {};
  for (const s of status.channels.stuck) stuck[s.sessionId] = s.continuedIn;
  return {
    ...withServer(state, status.server.status),
    debugApi: status.debugApi,
    appVersion: status.appVersion,
    rateLimits: status.rateLimits,
    stuck,
  };
}

/** Merges a `sessions` listing: unknown ids become listing-only rows, known ones keep their state. */
export function applyListing(state: CoreState, rows: readonly SessionRowView[]): CoreState {
  return { ...state, sessions: mergeRows(state.sessions, rows) };
}

/** Folds the result of any command that carries a session or a listing. */
export function applyResult(state: CoreState, result: CommandResult): CoreState {
  switch (result.type) {
    case "protectedChange":
      return applyEvent(state, { type: "protectedChange", proposal: result.proposal });
    case "sessions":
      return applyListing(state, result.rows);
    case "session":
      return applyEvent(state, { type: "snapshot", snapshot: result.snapshot });
    case "status":
      return applyStatus(state, result.status);
    case "askGrants":
      return { ...state, askGrants: { grants: result.grants, offers: result.offers } };
    case "chromeControl":
      return { ...state, chromeControl: result.view };
    default:
      return state;
  }
}

/** The error a command gets while Vibe is not installed yet (`serverUnavailable` / `notInstalled`). */
export function notInstalled(error: CoreError): boolean {
  return error.code === "serverUnavailable" && error.serverCode === "notInstalled";
}

/** The model while Vibe is not installed yet: the setup screen offers the install. */
export function applyNotInstalled(state: CoreState, error: CoreError): CoreState {
  return { ...state, server: { phase: "notInstalled", reason: error.message } };
}

/** The model after the core could not be reached (startup failure or a dead bridge). */
export function applyUnavailable(state: CoreState, error: CoreError): CoreState {
  return { ...state, server: { phase: "unavailable", reason: error.message } };
}
