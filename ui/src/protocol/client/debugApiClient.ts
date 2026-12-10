/**
 * Dev-mode client: a normal browser talking to a real core through the Debug API.
 * The browser cannot call the Debug API directly (it refuses any request with an `Origin` header
 * and needs a bearer token), so the Vite dev server proxies `/__vw/*` to it and adds the token
 * (`ui/vite.dev-bridge.ts`, development builds only). Commands arrive with `origin = debug-api`.
 * Depends on: ./types, the dev proxy. Called by: ./select (only when `import.meta.env.DEV`).
 * Invariants: same-origin requests only; the token never reaches this code; a dropped event
 * stream is reported to the store as `lagged` after it reconnects, so the model re-reads.
 * The stream sends no patch content (`sessionChanged` / `entryChanged` notices, see `change_notice` in
 * `crates/vw-debug-api/src/sse.rs`). This client follows each notice the way the Debug API documents: it reads the
 * chat and hands the store the result as a snapshot, one read at a time per chat, never one that is older than an
 * event the stream delivered meanwhile.
 */
import type { Command, CommandResult, CoreError, CoreEvent } from "../core";
import {
  CoreCallError,
  type CoreClient,
  type TerminalChunkHandler,
  type TerminalStream,
  type UiControlReply,
  type UiControlRequest,
  toCallError,
} from "./types";

const BASE = "/__vw";

/** Event names the Debug API stream uses (`crates/vw-debug-api/src/sse.rs`). */
export const EVENT_NAMES = [
  "snapshot",
  "change",
  "lagged",
  "server",
  "callbackOpened",
  "callbackAnswered",
  "refused",
  "alert",
  "sessionStuck",
  "sessionHolder",
  "queueReturned",
  "debugApi",
  "keyNeeded",
  "keyStatusChanged",
  "vibeInstall",
  "rateLimits",
  "terminal",
  "documentsAdded",
  "documentChanged",
  "changesUpdated",
  "previewChanged",
  "previewShowRequested",
  "browserChanged",
  "pagesChanged",
  "pageMenu",
  "blockedPagePress",
  "filesChanged",
  "lineCommentsChanged",
  "projectsChanged",
  "worktreesChanged",
  "gitBrowserChanged",
  "secretsChanged",
  "knowledgeChanged",
  "secretScan",
  "feedback",
  "gitIdentityAsked",
  "gitIdentityAskClosed",
  "protectedChange",
  "guardRefused",
  "dictation",
  "readAloud",
  "panelRead",
  "keepAwake",
  "pausedTools",
  "githubReads",
  "connectorSignIn",
  "marketInstall",
  "askOpened",
  "askClosed",
  "askGrants",
  "chromeControl",
] as const;

/**
 * The notices that stand in for a streamed patch (`crates/vw-debug-api/src/sse.rs` `change_notice`); each names the
 * chat (`sessionId`). Not core event names, so they are not in `EVENT_NAMES`.
 */
export const NOTICE_NAMES = ["sessionChanged", "entryChanged"] as const;

/** Reads of one chat that one notice burst may take: a read overtaken by a stream event is dropped and repeated. */
const MAX_NOTICE_READS = 4;

/** How often the dev client polls a terminal's output, and how much it reads at once. */
const TERMINAL_POLL_MS = 50;
const TERMINAL_READ_BYTES = 256 * 1024;

async function post<T>(path: string, body: unknown): Promise<T> {
  let response: Response;
  try {
    response = await fetch(`${BASE}${path}`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch (thrown) {
    throw toCallError(thrown);
  }
  const text = await response.text();
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch {
    throw toCallError(
      new Error(`the dev proxy answered ${String(response.status)} with a non-JSON body`),
    );
  }
  if (!response.ok) {
    const error = (json as { error?: CoreError }).error;
    throw error === undefined
      ? toCallError(new Error(`HTTP ${String(response.status)}`))
      : new CoreCallError(error);
  }
  return json as T;
}

function unsupported(message: string): Promise<never> {
  return Promise.reject(toCallError(new Error(message)));
}

/** The Debug-API-backed client for browser development. */
export function createDebugApiClient(): CoreClient {
  return {
    kind: "debug-api",
    execute: (command: Command) => post<CommandResult>("/commands", command),
    subscribe(onEvent) {
      const source = new EventSource(`${BASE}/events`);
      let opened = false;
      let stopped = false;
      source.onopen = () => {
        // A reopened stream starts with fresh snapshots; tell the store so it can re-read.
        if (opened) onEvent({ type: "lagged" });
        opened = true;
      };
      // Whole-object events seen per chat: a read that started before one of them may be older than it.
      const delivered = new Map<string, number>();
      const noteDelivered = (event: CoreEvent): void => {
        const id =
          event.type === "snapshot"
            ? event.snapshot.sessionId
            : event.type === "change"
              ? event.change.sessionId
              : null;
        if (id !== null) delivered.set(id, (delivered.get(id) ?? 0) + 1);
      };
      for (const name of EVENT_NAMES) {
        source.addEventListener(name, (message) => {
          const event = JSON.parse((message as MessageEvent<string>).data) as CoreEvent;
          noteDelivered(event);
          onEvent(event);
        });
      }
      const reading = new Set<string>();
      const again = new Set<string>();
      const follow = (sessionId: string): void => {
        if (reading.has(sessionId)) {
          again.add(sessionId);
          return;
        }
        reading.add(sessionId);
        void (async () => {
          try {
            for (let read = 1; read <= MAX_NOTICE_READS; read += 1) {
              again.delete(sessionId);
              const before = delivered.get(sessionId) ?? 0;
              const result = await post<CommandResult>("/commands", {
                type: "readSession",
                sessionId,
              });
              if (stopped) return;
              const overtaken = (delivered.get(sessionId) ?? 0) !== before;
              if (result.type === "session" && !(overtaken && read < MAX_NOTICE_READS)) {
                onEvent({ type: "snapshot", snapshot: result.snapshot });
              }
              if (!overtaken && !again.has(sessionId)) return;
            }
          } catch {
            // A failed read (the chat is gone, the bridge dropped) changes nothing; the next notice reads again.
          } finally {
            reading.delete(sessionId);
          }
        })();
      };
      for (const name of NOTICE_NAMES) {
        source.addEventListener(name, (message) => {
          const notice = JSON.parse((message as MessageEvent<string>).data) as {
            sessionId?: unknown;
          };
          if (typeof notice.sessionId === "string") follow(notice.sessionId);
        });
      }
      return Promise.resolve(() => {
        stopped = true;
        source.close();
      });
    },
    uiControl: {
      async next(waitMs) {
        const answer = await post<{ request: UiControlRequest | null }>("/ui/ui-client/poll", {
          waitMs,
        });
        return answer.request;
      },
      async reply(reply: UiControlReply) {
        await post<{ accepted: boolean }>("/ui/ui-client/reply", reply);
      },
    },
    pickFolder: () => unsupported("the folder picker works in the app, not in browser dev mode"),
    pickDocuments: () =>
      unsupported("the document picker works in the app, not in browser dev mode"),
    pickAttachments: () =>
      unsupported("the attach dialog works in the app, not in browser dev mode"),
    pickCertificate: () =>
      unsupported("the certificate picker works in the app, not in browser dev mode"),
    pickLibraryFiles: () =>
      unsupported("the library file picker works in the app, not in browser dev mode"),
    exportPage: () =>
      unsupported("saving through the save dialog works in the app, not in browser dev mode"),
    exportSession: () =>
      unsupported("saving through the save dialog works in the app, not in browser dev mode"),
    savePicture: () =>
      unsupported("saving through the save dialog works in the app, not in browser dev mode"),
    revealFolder: () => unsupported("showing a folder works in the app, not in browser dev mode"),
    openConfigFile: () =>
      unsupported("opening the config file works in the app, not in browser dev mode"),
    openVaultFolder: () =>
      unsupported("showing the vault folder works in the app, not in browser dev mode"),
    openLink: () => unsupported("opening a link works in the app, not in browser dev mode"),
    openMailLink: () =>
      unsupported("opening a mail link works in the app, not in browser dev mode"),
    notifyOs: () => unsupported("OS notifications work in the app, not in browser dev mode"),
    dismissOs: () => Promise.resolve(),
    onHostEvent: () => Promise.resolve(() => undefined),
    cliSharing: () =>
      Promise.reject(
        toCallError(new Error("the sharing switch works in the app, not in browser dev mode")),
      ),
    setDebugApi: () =>
      Promise.reject(
        toCallError(new Error("the Debug API switch works in the app, not in browser dev mode")),
      ),
    debugApiTokenItem: () =>
      Promise.reject(
        toCallError(new Error("the token is managed in the app, not in browser dev mode")),
      ),
    attachTerminal: (terminalId, onChunk) => Promise.resolve(pollTerminal(terminalId, onChunk)),
    // Updates belong to the installed app: browser dev mode has no update channel.
    updates: {
      subscribe: () => Promise.resolve(false),
      check: () => unsupported("updates work in the app, not in browser dev mode"),
      download: () => unsupported("updates work in the app, not in browser dev mode"),
      install: () => unsupported("updates work in the app, not in browser dev mode"),
      setAutoDownload: () => unsupported("updates work in the app, not in browser dev mode"),
      openReleasePage: () => unsupported("updates work in the app, not in browser dev mode"),
    },
  };
}

/**
 * Browser dev mode has no byte stream: it reads the output as text from the last offset, from
 * the start of the scrollback on. No flow control (dev only); stops on the first error (the
 * terminal was closed).
 */
function pollTerminal(terminalId: string, onChunk: TerminalChunkHandler): TerminalStream {
  // An object, so the loop sees `detach` flip the flag across its awaits.
  const state = { open: true };
  let from = 0;
  const loop = async (): Promise<void> => {
    while (state.open) {
      let text: string;
      try {
        const result = await post<CommandResult>("/commands", {
          type: "terminal",
          request: { op: "read", terminalId, from, maxBytes: TERMINAL_READ_BYTES },
        });
        if (result.type !== "terminal" || result.result.type !== "output") return;
        from = result.result.output.end;
        text = result.result.output.text;
      } catch {
        return;
      }
      // A chunk arriving after `detach` is dropped by the view (it checks its own disposal).
      if (text.length > 0) onChunk(text, () => undefined);
      else await new Promise((resolve) => setTimeout(resolve, TERMINAL_POLL_MS));
    }
  };
  void loop();
  return {
    detach() {
      state.open = false;
    },
  };
}
