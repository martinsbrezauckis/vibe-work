/**
 * A scripted `CoreClient` for UI tests: records every command, answers from a table, lets a test
 * push core events as if they came from Rust, and exposes the UI-control transport as a queue.
 * Synthetic data only. Depends on: ui/src/protocol/client/types.
 */
import { drives } from "./uiContracts";
import { vi } from "vitest";

import type {
  CliSharingView,
  CoreClient,
  DocumentsPicked,
  PickedFile,
  ExecuteOptions,
  FolderPurpose,
  HandOverView,
  HostEvent,
  OsNotification,
  SendToRequest,
  SendToView,
  TerminalChunkHandler,
  UpdateView,
  UiControlReply,
  UiControlRequest,
} from "../../../../ui/src/protocol/client/types";
import { CoreCallError } from "../../../../ui/src/protocol/client/types";
import type {
  Command,
  CommandResult,
  CoreError,
  CoreEvent,
  CoreStatus,
  PagesResult,
  SessionExportView,
} from "../../../../ui/src/protocol/core";

export const RUNNING_STATUS: CoreStatus = {
  appVersion: "0.0.0",
  vibeVersion: "9.9.9",
  uptimeMs: 1,
  server: {
    status: {
      state: "running",
      generation: 1,
      serverName: "fake-vibe",
      serverVersion: "9.9.9",
      needsResume: [],
      recovering: [],
    },
    pid: 1,
    stderrTail: [],
  },
  debugApi: { enabled: false, reason: "off" },
  loadedSessions: [],
  channels: { open: [], foreignDropped: 0, resyncReads: 0, stuck: [] },
  rateLimits: null,
};

export interface FakeClient extends CoreClient {
  commands: Command[];
  /**
   * Who the host attributes each command to (same order as `commands`), as the real host does: `debug-api` while a
   * `ui/*` request that may act is pending (queued, served or acknowledged and not finished; pure reads do not
   * count, `crates/vw-host/src/ui_grants.rs` `drives`), else `ui`. The page cannot change it: every command is the
   * window's, and the host only attributes (and, for the routes in its grant table, grants) by the request.
   */
  origins: string[];
  /** The options each command was sent with (same order as `commands`): only `{origin: "window"}` exists. */
  options: (ExecuteOptions | undefined)[];
  /**
   * Whether the page is serving a Debug API action right now (renderShell sets it): the host's driving rule also
   * covers a request a test hands to `uiControl.handle` directly, without this transport.
   */
  servingProbe?: () => boolean;
  /** Sets the answer for a command type (a result, or a CoreError to reject with). */
  answer(type: Command["type"], result: CommandResult | CoreError): void;
  /** Answers a command type from a function of the command (paging, per-method replies). */
  answerWith(
    type: Command["type"],
    reply: (command: Command) => CommandResult | CoreError,
  ): void;
  /** Delivers an event to the subscriber, as the Rust side would. */
  emit(event: CoreEvent): void;
  /** Queues a UI-control request for the UI's loop to pick up. */
  request(request: UiControlRequest): void;
  replies: UiControlReply[];
  /** Delivers a host event (an OS notification was clicked). */
  emitHost(event: HostEvent): void;
  /** "Send to Vibe Work": keeps a hand-over and tells the subscriber, as the app's inbox does. */
  /** Queues a hand-over; the next `take` stamps its batch id (one per take). */
  emitHandOver(view: Omit<HandOverView, "batch">): void;
  /** How many times the window said it showed what it took. */
  handOverShown: number;
  /** The batch ids of each acknowledgement, in order. */
  handOverShownBatches: number[][];
  /** The "Right-click menus" switch: each request, and the view it answers (`sendToView`). */
  sendToRequests: SendToRequest[];
  sendToView: SendToView;
  sendTo(request: SendToRequest): Promise<SendToView>;
  /** Notifications the UI asked the host to show. */
  notifications: OsNotification[];
  pickFolder: ReturnType<
    typeof vi.fn<(purpose?: FolderPurpose) => Promise<string | null>>
  >;
  /** The native document picker: answers what `pickedDocuments` holds (default: nothing). */
  pickDocuments: ReturnType<typeof vi.fn<() => Promise<DocumentsPicked>>>;
  /** The native attach dialog: answers what `pickedAttachments` holds (default: nothing). */
  pickAttachments: ReturnType<typeof vi.fn<() => Promise<PickedFile[]>>>;
  pickedAttachments: PickedFile[];
  pickedDocuments: DocumentsPicked;
  /** The native certificate picker: answers `pickedCertificate` (default: cancelled). */
  pickCertificate: ReturnType<typeof vi.fn<() => Promise<string | null>>>;
  pickedCertificate: string | null;
  /** The native library picker: answers an empty upload unless a test replaces it. */
  pickLibraryFiles: ReturnType<
    typeof vi.fn<(libraryId: string) => Promise<CommandResult>>
  >;
  exportPage: ReturnType<
    typeof vi.fn<
      (sessionId: string, path: string) => Promise<PagesResult | null>
    >
  >;
  /** the save dialog of "Export as Markdown" (default: cancelled). */
  exportSession: ReturnType<
    typeof vi.fn<(sessionId: string) => Promise<SessionExportView | null>>
  >;
  /** the save dialog of a diagram picture (default: cancelled). */
  savePicture: ReturnType<
    typeof vi.fn<(png: string) => Promise<string | null>>
  >;
  revealFolder: ReturnType<typeof vi.fn<(path: string) => Promise<void>>>;
  /** The app's own config file, opened by the Open button of a repair notice (default: opened). */
  openConfigFile: ReturnType<typeof vi.fn<() => Promise<"shown">>>;
  openVaultFolder: ReturnType<typeof vi.fn<() => Promise<void>>>;
  openLink: ReturnType<typeof vi.fn<(url: string) => Promise<void>>>;
  openMailLink: ReturnType<typeof vi.fn<(url: string) => Promise<void>>>;
  cliSharing: ReturnType<
    typeof vi.fn<(share?: boolean) => Promise<CliSharingView>>
  >;
  setDebugApi: ReturnType<typeof vi.fn<(enabled: boolean) => Promise<void>>>;
  debugApiTokenItem: ReturnType<
    typeof vi.fn<(rotate: boolean) => Promise<string | null>>
  >;
  /**
   * The update flow . Default: this build has no update channel (`subscribe` answers false). A test
   * sets `updateChannel = true` before the app starts, then pushes views with `emitUpdate`.
   */
  updateChannel: boolean;
  emitUpdate(view: UpdateView): void;
  /** Every update call, with whom the host attributes it to (as `origins`). */
  updateCalls: { name: string; origin: string; arg?: unknown }[];
  /** Makes the next call of this name reject with this error code and message. */
  updateFailure: Map<string, { code: CoreError["code"]; message: string }>;
  /** Output handlers of attached terminal views, by terminal id . */
  terminalStreams: Map<string, TerminalChunkHandler>;
  /** Terminal ids whose stream was detached. */
  detached: string[];
}

export function fakeClient(kind: CoreClient["kind"] = "fake"): FakeClient {
  type Answer =
    | CommandResult
    | CoreError
    | ((command: Command) => CommandResult | CoreError);
  const answers = new Map<string, Answer>([
    ["copyText", { type: "done" }],
    // Model-only UI fixtures have no key service, matching the core's explicit refusal.
    [
      "keys",
      {
        code: "keyService",
        serverCode: "notConfigured",
        message: "No key service",
        method: null,
        summary: null,
      },
    ],
    ["readStatus", { type: "status", status: RUNNING_STATUS }],
    [
      "viewSession",
      {
        type: "reply",
        result: null,
        clientUserMessageId: null,
        userEntryIds: [],
      },
    ],
    [
      "listSessions",
      { type: "sessions", rows: [], nextCursor: null, continueSessionId: null },
    ],
    // The New chat screen's owner: a fresh id after each hand-over, the folder echoed back.
    [
      "newChat",
      (() => {
        let owner = 1;
        let folder: string | undefined;
        return (command: Command): CommandResult => {
          if (command.type === "newChat") {
            if (command.request.op === "adopt") owner += 1;
            if (command.request.op === "setFolder")
              folder = command.request.folder;
          }
          return {
            type: "newChat",
            view: {
              ownerId: `new-chat-${String(owner)}`,
              ...(folder === undefined ? { home: "/home/you" } : { folder }),
            },
          };
        };
      })(),
    ],
    // no session grants unless a test scripts them (the window reads them with the status).
    ["askGrants", { type: "askGrants", grants: [], offers: [], removed: 0 }],
    // A mounted Settings pane can read an empty own-skills list without every shell fixture scripting one.
    [
      "skillsLocal",
      {
        type: "skillsLocal",
        result: { kind: "list", skills: [], reservedNames: [] },
      },
    ],
    // nothing is left running unless a test scripts it.
    [
      "processes",
      (command: Command): CommandResult | CoreError => {
        if (command.type !== "processes" || command.request.op === "stop")
          return {
            code: "notFound",
            message: "that process is not on the list",
            method: null,
            summary: null,
            serverCode: null,
          };
        return command.request.op === "leftRunning"
          ? { type: "processes", result: { kind: "leftRunning", items: [] } }
          : {
              type: "processes",
              result: {
                kind: "afterDelete",
                asked: false,
                stopped: [],
                failed: [],
                left: [],
              },
            };
      },
    ],
  ]);
  let handler: ((event: CoreEvent) => void) | null = null;
  let hostHandler: ((event: HostEvent) => void) | null = null;
  let handOverWaiting: (() => void) | null = null;
  const handOvers: Omit<HandOverView, "batch">[] = [];
  let handOverBatch = 0;
  let updateHandler: ((view: UpdateView) => void) | null = null;
  const updateCall = (
    name: string,
    origin: string,
    arg?: unknown,
  ): Promise<void> => {
    client.updateCalls.push({
      name,
      origin,
      ...(arg === undefined ? {} : { arg }),
    });
    const failure = client.updateFailure.get(name);
    if (failure !== undefined) {
      client.updateFailure.delete(name);
      return Promise.reject(
        new CoreCallError({
          ...failure,
          method: null,
          summary: null,
          serverCode: null,
        }),
      );
    }
    return Promise.resolve();
  };
  const queue: UiControlRequest[] = [];
  const waiters: ((r: UiControlRequest | null) => void)[] = [];
  const pending = new Map<string, boolean>();
  const attributed = (): string =>
    [...pending.values()].some(Boolean) || client.servingProbe?.() === true
      ? "debug-api"
      : "ui";
  const client: FakeClient = {
    kind,
    commands: [],
    origins: [],
    options: [],
    replies: [],
    notifications: [],
    pickFolder: vi.fn<(purpose?: FolderPurpose) => Promise<string | null>>(() =>
      Promise.resolve("/work/picked"),
    ),
    pickedDocuments: { added: [], refused: [] },
    pickedCertificate: null,
    pickCertificate: vi.fn<() => Promise<string | null>>(() =>
      Promise.resolve(client.pickedCertificate),
    ),
    pickAttachments: vi.fn<() => Promise<PickedFile[]>>(() =>
      Promise.resolve(client.pickedAttachments),
    ),
    pickedAttachments: [],
    pickDocuments: vi.fn<() => Promise<DocumentsPicked>>(() =>
      Promise.resolve(client.pickedDocuments),
    ),
    pickLibraryFiles: vi.fn<(libraryId: string) => Promise<CommandResult>>(() =>
      Promise.resolve({
        type: "libraries",
        result: { kind: "uploaded", added: [], refused: [] },
      } as CommandResult),
    ),
    exportPage: vi.fn<
      (sessionId: string, path: string) => Promise<PagesResult | null>
    >(() => Promise.resolve(null)),
    exportSession: vi.fn<
      (sessionId: string) => Promise<SessionExportView | null>
    >(() => Promise.resolve(null)),
    savePicture: vi.fn<(png: string) => Promise<string | null>>(() =>
      Promise.resolve(null),
    ),
    revealFolder: vi.fn<(path: string) => Promise<void>>(() =>
      Promise.resolve(),
    ),
    openConfigFile: vi.fn<() => Promise<"shown">>(() =>
      Promise.resolve("shown"),
    ),
    openVaultFolder: vi.fn<() => Promise<void>>(() => Promise.resolve()),
    openLink: vi.fn<(url: string) => Promise<void>>(() => Promise.resolve()),
    openMailLink: vi.fn<(url: string) => Promise<void>>(() =>
      Promise.resolve(),
    ),
    notifyOs(notification) {
      client.notifications.push(notification);
      return Promise.resolve();
    },
    dismissOs: vi.fn<(notificationId: number) => Promise<void>>(() =>
      Promise.resolve(),
    ),
    onHostEvent(onEvent) {
      hostHandler = onEvent;
      return Promise.resolve(() => {
        hostHandler = null;
      });
    },
    emitHost(event) {
      hostHandler?.(event);
    },
    handOver: {
      subscribe(onWaiting) {
        handOverWaiting = onWaiting;
        if (handOvers.length > 0) onWaiting();
        return Promise.resolve(() => {
          handOverWaiting = null;
        });
      },
      take: () => {
        const views = handOvers.splice(0);
        if (views.length === 0) return Promise.resolve([]);
        handOverBatch += 1;
        const batch = handOverBatch;
        return Promise.resolve(views.map((view) => ({ ...view, batch })));
      },
      shown: (batches) => {
        client.handOverShown += 1;
        client.handOverShownBatches.push([...batches]);
        return Promise.resolve();
      },
    },
    handOverShown: 0,
    handOverShownBatches: [],
    emitHandOver(view) {
      handOvers.push(view);
      handOverWaiting?.();
    },
    sendToRequests: [],
    sendToView: {
      system: "linux",
      supported: true,
      on: false,
      underMoreOptions: false,
      offer: false,
    },
    sendTo(request) {
      client.sendToRequests.push(request);
      if (request.op === "set")
        client.sendToView = {
          ...client.sendToView,
          on: request.on,
          offer: false,
        };
      if (request.op === "notNow")
        client.sendToView = { ...client.sendToView, offer: false };
      return Promise.resolve(client.sendToView);
    },
    answer: (type, result) => void answers.set(type, result),
    answerWith: (type, reply) => void answers.set(type, reply),
    execute(command, options) {
      client.commands.push(command);
      client.origins.push(attributed());
      client.options.push(options);
      const scripted = answers.get(command.type);
      const answer =
        typeof scripted === "function" ? scripted(command) : scripted;
      if (answer === undefined)
        return Promise.reject(
          new CoreCallError({
            code: "internal",
            message: `no scripted answer for ${command.type}`,
            method: null,
            summary: null,
            serverCode: null,
          }),
        );
      return "type" in answer
        ? Promise.resolve(answer)
        : Promise.reject(new CoreCallError(answer));
    },
    subscribe(onEvent) {
      handler = onEvent;
      return Promise.resolve(() => {
        handler = null;
      });
    },
    emit(event) {
      if (handler === null) throw new Error("nobody is subscribed");
      handler(event);
    },
    uiControl: {
      next: (waitMs) =>
        new Promise((resolve) => {
          const ready = queue.shift();
          if (ready !== undefined) resolve(ready);
          else {
            waiters.push(resolve);
            // A timed-out waiter leaves the list, so a later request is not handed to it and lost.
            setTimeout(
              () => {
                const at = waiters.indexOf(resolve);
                if (at >= 0) waiters.splice(at, 1);
                resolve(null);
              },
              Math.min(waitMs, 20),
            );
          }
        }),
      reply(reply) {
        client.replies.push(reply);
        // The final reply ends the request; an acknowledgement (`pending`) keeps it.
        if (!(reply.ok && reply.pending === true)) pending.delete(reply.id);
        return Promise.resolve();
      },
    },
    request(request) {
      pending.set(request.id, drives(request));
      const waiter = waiters.shift();
      if (waiter !== undefined) waiter(request);
      else queue.push(request);
    },
    cliSharing: vi.fn<(share?: boolean) => Promise<CliSharingView>>((share) =>
      Promise.resolve({
        share: share ?? true,
        cliHomeFound: true,
        cliVersion: null,
        bundledVersion: "2.26.0",
        versionMismatch: false,
      }),
    ),
    setDebugApi: vi.fn<(enabled: boolean) => Promise<void>>(() =>
      Promise.resolve(),
    ),
    debugApiTokenItem: vi.fn<(rotate: boolean) => Promise<string | null>>(() =>
      Promise.resolve("vibe-work-secret-deb06a9100000001"),
    ),
    updateChannel: false,
    updateCalls: [],
    updateFailure: new Map(),
    emitUpdate(view) {
      updateHandler?.(view);
    },
    updates: {
      subscribe(onView) {
        updateHandler = onView;
        return Promise.resolve(client.updateChannel);
      },
      check: () => updateCall("check", attributed()),
      download: () => updateCall("download", attributed()),
      install: () => updateCall("install", attributed()),
      setAutoDownload: (enabled) =>
        updateCall("setAutoDownload", attributed(), enabled),
      openReleasePage: () => updateCall("openReleasePage", attributed()),
    },
    terminalStreams: new Map(),
    detached: [],
    attachTerminal(terminalId, onChunk) {
      client.terminalStreams.set(terminalId, onChunk);
      return Promise.resolve({
        detach() {
          client.terminalStreams.delete(terminalId);
          client.detached.push(terminalId);
        },
      });
    },
  };
  return client;
}

/** A `PublicSessionState` (loosely typed, as the core passes it) for one session. */
export function sessionState(
  id: string,
  status: unknown,
  extra: Record<string, unknown> = {},
) {
  return {
    eventId: 1,
    session: {
      id,
      title: `Session ${id}`,
      status,
      cwd: "/work/alpha",
      updatedAt: 100,
      createdAt: 1,
      ...extra,
    },
    history: [],
    turns: [],
    activeCallbacks: [],
  };
}

export function snapshot(
  id: string,
  status: unknown = { type: "idle" },
  extra: Record<string, unknown> = {},
): CoreEvent {
  return {
    type: "snapshot",
    snapshot: {
      sessionId: id,
      state: sessionState(id, status, extra),
      lastEventId: 1,
      localOnly: false,
      resyncPending: false,
      interruptedTurns: [],
    },
  } as CoreEvent;
}
