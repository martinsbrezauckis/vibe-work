/**
 * The typed client interface over the core API: the only way the UI talks to Rust.
 * Two implementations: Tauri IPC (the real app) and the Debug API through the dev proxy
 * (a normal browser against a real core); tests use a scripted fake.
 * Depends on: protocol/core (generated types). Called by: state/coreStore, state/uiControl, main.
 * Invariants: every failure is a `CoreCallError` carrying a `CoreError` (never a raw string); the
 * client holds no state of its own.
 */
import type {
  Command,
  CommandResult,
  CoreError,
  CoreEvent,
  DocumentRefusal,
  DocumentView,
  PagesResult,
  SessionExportView,
} from "../core";

/** How `openConfigFile` brought the file to the person (`vw_host::ConfigFileOpened`). */
export type ConfigFileOpened = "shown";

/** What a natively picked folder is for; Rust titles the picker by it (a project folder by default). */
export type FolderPurpose = "work" | "knowledge";

/** What the native document picker added (`vw_host::DocumentsPicked`). Never a path. */
export interface DocumentsPicked {
  added: DocumentView[];
  refused: DocumentRefusal[];
}

/** One file the native attach dialog returned (`picked_files::PickedFile`): never a path. */
export interface PickedFile {
  name: string;
  size: number;
  /** Base64 content; `null` when the file is over the documents limit or could not be read. */
  data: string | null;
}

/** A failed core call. */
export class CoreCallError extends Error {
  /** The structured error from the core (or synthesized for transport failures). */
  readonly error: CoreError;

  constructor(error: CoreError) {
    super(error.message);
    this.name = "CoreCallError";
    this.error = error;
  }
}

/** One UI-control request from the Debug API (`POST /ui/<name>`), waiting for this UI. */
export interface UiControlRequest {
  id: string;
  name: string;
  body: unknown;
}

/** The answer to one UI-control request. */
export type UiControlReply =
  | { id: string; ok: true; value: unknown; pending?: true }
  | {
      id: string;
      ok: false;
      error: { code: CoreError["code"]; message: string; serverCode?: string | null };
    };

/** How the UI receives and answers Debug API `ui/*` requests. */
export interface UiControlTransport {
  /** Waits up to `waitMs` for the next request; `null` when none arrived. */
  next(waitMs: number): Promise<UiControlRequest | null>;
  /** Answers one request. */
  reply(reply: UiControlReply): Promise<void>;
}

/** Something the host (not Vibe) tells the UI; mirrors `vw_host::HostEvent`. */
export type HostEvent =
  | { type: "openSession"; sessionId: string; notificationId?: number }
  | { type: "openUpdates" }
  | { type: "browserSaveContext"; sessionId: string }
  | { type: "browserPointContext"; sessionId: string }
  /** The Linux tray host came or went; the close-to-tray setting reads its row again. */
  | { type: "trayHost"; available: boolean };

/** Where the update flow is (mirrors `vw_host::update_flow::Phase`). */
export type UpdatePhase =
  | { type: "idle" }
  | { type: "checking" }
  | { type: "available"; version: string; notes: string | null }
  /** The new version needs a newer system than this computer has; nothing is downloaded. */
  | { type: "osTooOld"; version: string; os: string; minimum: string; current: string }
  | {
      type: "downloading";
      version: string;
      notes: string | null;
      received: number;
      total: number | null;
    }
  | { type: "ready"; version: string; notes: string | null }
  | { type: "installing"; version: string }
  | { type: "restarting"; version: string }
  | {
      type: "failed";
      stage: "check" | "download" | "install";
      error: string;
      version: string | null;
    };

/** What the update flow shows (mirrors `vw_host::update_flow::UpdateView`; a private Rust test pins the JSON). */
export interface UpdateView {
  current: string;
  /** `inApp`: update here. `linkOnly`: use the release page. `macosTranslocated` / `macosReadOnly`: move this copy first. */
  mode: "inApp" | "linkOnly" | "macosTranslocated" | "macosReadOnly";
  /** The "Download updates automatically" setting. */
  autoDownload: boolean;
  /** The offered version's release page: always the official repository's tag, built by the host (never a link from the update manifest). */
  releasePage: string | null;
  /** Unix seconds of the last finished check. */
  lastChecked: number | null;
  phase: UpdatePhase;
}

/** The update commands. Absent in browser dev mode (`subscribe` then reports no channel). */
export interface UpdatesClient {
  /** Starts the view stream (the current view first). `false`: this build has no update channel. */
  subscribe(onView: (view: UpdateView) => void): Promise<boolean>;
  /**
   * Why a build that carries an update channel makes no update check (the refused channel's plain text); `null` for
   * a build without a channel. Absent in clients that cannot know it.
   */
  offReason?(): Promise<string | null>;
  /** Checks now. Resolves when the check (and an automatic download) finished. */
  check(): Promise<void>;
  /** Downloads the offered update (the window's click; a `ui/updates download` request clicks it). */
  download(): Promise<void>;
  /** "Install and restart" (the click is the agreement). The core refuses without a recorded agreement. */
  install(): Promise<void>;
  /** Saves "Download updates automatically". */
  setAutoDownload(enabled: boolean): Promise<void>;
  /** Opens the offered version's release page in the system browser. */
  openReleasePage(): Promise<void>;
}

/** What the UI asks the host to show as an OS notification (`vw_host::NotifyRequest`). */
export interface OsNotification {
  sessionId: string;
  /** In-app history entry to mark read on activation; omitted by older callers. */
  notificationId?: number;
  title: string;
  body: string;
  /**
   * Set when the webview has no focus, and for every request shown in the app's own confirmation window: the host
   * shows nothing if one of the app's own windows, such as that confirmation window, is in front (the person is
   * looking at the app); behind another app the toast shows.
   */
  skipWhenAppInFront?: boolean;
}

/** Per-call options of `CoreClient.execute`. */
export interface ExecuteOptions {
  /**
   * `window`: what the view sends by itself (such as a terminal's focus report), not part of a Debug API action
   * being served, so the action's reply does not wait for it. Every command is the window's either way: no option
   * can claim the Debug API origin (`crates/vw-host/src/ui_grants.rs` decides that in Rust).
   */
  origin?: "window";
}

/**
 * One terminal's output stream. Chunks arrive in order: first the scrollback replay,
 * then live output. The view calls `done()` for each chunk once it has rendered it; that is the
 * flow control that keeps a 50 MB `cat` from flooding the window.
 */
export interface TerminalStream {
  /** Stops the stream; the terminal keeps running and buffering in the core. */
  detach(): void;
}

/** Receives one output chunk; `done` acknowledges it after rendering. */
export type TerminalChunkHandler = (chunk: Uint8Array | string, done: () => void) => void;

/** The core as the UI sees it. */
export interface CoreClient {
  /** Native desktop lifecycle; absent in browser development and older test clients. */
  desktop?: DesktopClient;
  /** Which transport this is (shown in diagnostics and tests). */
  readonly kind: "tauri" | "debug-api" | "fake";
  /**
   * Executes one command with `origin = ui` (Tauri; the host's grants aside) or `debug-api` (browser dev mode: the
   * dev proxy is the owner, `ui/vite.dev-bridge.ts`, development only).
   */
  execute(command: Command, options?: ExecuteOptions): Promise<CommandResult>;
  /**
   * Starts the event stream: first a snapshot of every loaded session, then changes. A second
   * call replaces the first stream. Returns the function that stops listening.
   */
  subscribe(onEvent: (event: CoreEvent) => void): Promise<() => void>;
  /** The `ui/*` request transport. */
  readonly uiControl: UiControlTransport;
  /**
   * Opens the native folder picker (Rust owns it and its title, no path comes from the webview), registers the
   * choice with the gate and returns it; `null` when cancelled. `purpose` picks the title: a project folder
   * (`"work"`, the default) or a Knowledge base place (`"knowledge"`). Unsupported in browser dev mode.
   */
  pickFolder(purpose?: FolderPurpose): Promise<string | null>;
  /**
   * Opens the native file picker for documents (Rust owns it; no path comes from or goes to the
   * webview) and adds the chosen files to the core. Unsupported in browser dev mode.
   */
  pickDocuments(): Promise<DocumentsPicked>;
  /**
   * Opens the same native attach dialog (one title and filter on every OS) and returns the chosen files as name, size
   * and bytes for the composer's own router; empty when cancelled. Unsupported in browser dev mode.
   */
  pickAttachments(): Promise<PickedFile[]>;
  /**
   * Opens the native file picker for the company's certificate file (Settings > Network; Rust owns the dialog) and
   * returns the chosen path, or `null` when cancelled. The path is not a secret; the core checks the file when the
   * setting is saved. Unsupported in browser dev mode (type the path instead).
   */
  pickCertificate(): Promise<string | null>;
  /**
   * Opens the native file picker for a library (Rust owns it, the webview names only the library) and
   * uploads the chosen files to Mistral. Answers the `libraries` result (added, refused). Unsupported in browser dev
   * mode (use the `upload` request with the bytes instead).
   */
  pickLibraryFiles(libraryId: string): Promise<CommandResult>;
  /**
   * "Share as one file": opens the native save dialog (Rust owns it; the webview names only the session
   * and the page) and writes the page there as one self-contained HTML file. `null` when the user cancelled.
   * Unsupported in browser dev mode (the Debug API saves with `exportPage {destination}` instead).
   */
  exportPage(sessionId: string, path: string): Promise<PagesResult | null>;
  /**
   * "Export as Markdown": opens the native save dialog (Rust owns it; the webview names only the session)
   * and writes the whole session there. `null` when the user cancelled. Unsupported in browser dev mode (the Debug
   * API exports with `sessionTools {op: "export", destination}` instead).
   */
  exportSession(sessionId: string): Promise<SessionExportView | null>;
  /**
   * Saves a diagram picture: `png` is the PNG as base64 without a `data:` prefix. Rust checks it (a PNG of at most
   * 4 MiB, each side 1 to 8192 pixels), opens the native save dialog (the webview never names a place) and writes
   * the file there. Answers the path written, or `null` when the user cancelled. Unsupported in browser dev mode
   * (the Debug API saves with `savePicture {png, destination}` instead). Copying the picture is the core command
   * `copyPicture {png}`.
   */
  savePicture(png: string): Promise<string | null>;
  /** Shows a session's folder in the file manager (the host refuses other paths). */
  revealFolder(path: string): Promise<void>;
  /**
   * Opens the app's own Vibe config file with the system's app for it (the Open button of a config repair notice).
   * It takes no path: the core names the file. Answers `"shown"` after dispatching its file manager. Unsupported in
   * browser dev mode.
   */
  openConfigFile(): Promise<ConfigFileOpened>;
  /**
   * Shows the app's own vault folder in the file manager (the Open folder button of a refused vault start). It takes
   * no path: the core names the folder, and nothing in it is opened, moved or deleted. Unsupported in browser dev mode.
   */
  openVaultFolder(): Promise<void>;
  /**
   * Opens a web link (http/https only) in the system browser, after the user confirmed it in the
   * link dialog. The host validates the URL again; the main window never navigates.
   * Unsupported in browser dev mode.
   */
  openLink(url: string): Promise<void>;
  /**
   * Opens a `mailto:` link to one plain address in the system's mail program (Settings › About contact).
   * The host refuses anything else. Unsupported in browser dev mode.
   */
  openMailLink(url: string): Promise<void>;
  /** Shows an OS notification; a click arrives through `onHostEvent`. Unsupported in dev mode. */
  notifyOs(notification: OsNotification): Promise<void>;
  /** Withdraws the app's OS notification when its ask no longer needs an answer. */
  dismissOs(notificationId: number): Promise<void>;
  /**
   * Brings an agent's waiting confirmation window (ask `askId`) to the front; false when none is open. It never
   * answers. Absent in browser dev mode.
   */
  showPrompt?(askId: string): Promise<boolean>;
  /** Starts the host event stream; returns the function that stops listening. */
  onHostEvent(onEvent: (event: HostEvent) => void): Promise<() => void>;
  /**
   * "Send to Vibe Work": files, folders and text other programs handed over (absent in browser dev mode).
   * `subscribe` calls `onWaiting` whenever hand-overs wait (at once when some already do); `take` takes them all; `shown` follows when the person has dealt with a note (sent the message, or Try again).
   */
  handOver?: {
    subscribe(onWaiting: () => void): Promise<() => void>;
    take(): Promise<HandOverView[]>;
    /** Tells the app the person dealt with the notes of these batches: it forgets only their names. */
    shown(batches: readonly number[]): Promise<void>;
  };
  /** The "Right-click menus" switch and its one-time question (absent in browser dev mode). */
  sendTo?(request: SendToRequest): Promise<SendToView>;
  /**
   * The CLI session-sharing switch: saves `share` first when given, then returns the switch,
   * whether the Vibe CLI's home exists and both Vibe versions. A change applies at the next start.
   * Unsupported where the host cannot.
   */
  cliSharing(share?: boolean): Promise<CliSharingView>;
  /** Read-only saved-chat notice for the native window, absent outside the app. */
  inactiveChatHint?: () => Promise<InactiveChatHintView | null>;
  /** The update flow. */
  readonly updates: UpdatesClient;
  /** Turns the Debug API on or off and remembers it; unsupported where the host cannot. */
  setDebugApi(enabled: boolean): Promise<void>;
  /**
   * The existing Debug API vault item id, or null when absent (historical method name).
   * Creates or regenerates only when requested. Never returns the value; copy uses the ordinary user-only vault command.
   */
  debugApiTokenItem(rotate: boolean): Promise<string | null>;
  /**
   * Streams a terminal's output into `onChunk` (scrollback first). Tauri: raw bytes on a Channel
   * with acknowledgements; browser dev mode: polls the `read` command (no flow control).
   */
  attachTerminal(terminalId: string, onChunk: TerminalChunkHandler): Promise<TerminalStream>;
}

/** Normalizes anything a transport throws into a `CoreCallError`. */
export function toCallError(thrown: unknown): CoreCallError {
  if (thrown instanceof CoreCallError) return thrown;
  if (typeof thrown === "object" && thrown !== null && "code" in thrown && "message" in thrown) {
    const e = thrown as Partial<CoreError>;
    return new CoreCallError({
      code: e.code ?? "internal",
      message: String(e.message),
      method: e.method ?? null,
      summary: e.summary ?? null,
      serverCode: e.serverCode ?? null,
      // Only a name the window knows; anything else is dropped.
      ...(e.repair === "appConfig" ? { repair: e.repair } : {}),
    });
  }
  const message = thrown instanceof Error ? thrown.message : String(thrown);
  return new CoreCallError({
    code: "internal",
    message,
    method: null,
    summary: null,
    serverCode: null,
  });
}

/** One native hand-over: admitted document facts and source paths, folders, text, and refusals. */
export interface HandOverView {
  /** The take this hand-over came with; the app forgets its names only when `shown` names the batch. */
  batch: number;
  files: { path: string; document: DocumentView }[];
  folders: string[];
  text: { text: string; from?: string } | null;
  refused: { name: string; reason: string }[];
}

/** A request of the "Right-click menus" switch (`vw_host::send_to::SendToRequest`). */
export type SendToRequest = { op: "read" } | { op: "set"; on: boolean } | { op: "notNow" };

/** The switch as the host reports it (`vw_host::send_to::SendToView`). */
export interface SendToView {
  system: "windows" | "macos" | "linux" | "other";
  supported: boolean;
  on: boolean;
  underMoreOptions: boolean;
  /** Show the one-time question. */
  offer: boolean;
}

/** What `cli_sharing` answers (`vw_host::cli_sharing::CliSharingView`). */
export interface CliSharingView {
  share: boolean;
  cliHomeFound: boolean;
  cliVersion: string | null;
  bundledVersion: string | null;
  versionMismatch: boolean;
}

/** Which saved-chat location the running app is currently leaving out. */
export interface InactiveChatHintView {
  direction: "managed" | "shared";
  /** Opaque key for remembering a dismissal as long as that set of chats stays the same. */
  state: string;
}

/** The main window receives only the failed lookup's episode, hostname and available settings action. */
export interface ProxyLookupNoticeView {
  id: number;
  host: string;
  canTurnOff: boolean;
}
/** ShellX Cut's native installer card. The host chooses the only eligible location. */
export type CutInstallAction = "state" | "download" | "start" | "cancel";
/** Native install availability, a completed action, or a verified offer ready to start. */
export type CutInstallReply =
  | { state: "unavailable" | "available" | "finished" }
  | { state: "ready"; offer: string; version: string; publisher: string };
/** Ask the desktop host for Cut install state or submit an install action. */
export type CutInstaller = (
  action: CutInstallAction,
  gesture?: Event,
  offer?: string,
) => Promise<CutInstallReply>;

/** The desktop host's supported Cut connector state, Add and Turn off requests. */
export type CutConnectorAction = "state" | "add" | "off";
/** Native Cut connector state or the host's reason for refusing an action. */
export type CutConnectorReply =
  | { state: "unavailable" | "available" | "connected" | "off" | "declined" }
  | { state: "refused" | "stopPending"; reason: string };
/** Invoke a Cut connector request through the desktop host's checked path. */
export type CheckedCutConnector = (
  action: CutConnectorAction,
  gesture?: Event,
) => Promise<CutConnectorReply>;

/** Native lifecycle wiring (mirrors vw_host::tray::TrayView). */
export interface DesktopClient {
  shellxCut?: CutInstaller;
  shellxCutConnector?: CheckedCutConnector;
  /** Desktop-window activation, independent of focus moving between its native child webviews. */
  subscribeFocus?: (onFocus: (focused: boolean) => void) => Promise<() => void>;
  /** Waiting chats not yet opened; native hosts paint the Dock/taskbar and tray together. */
  attention?(count: number): Promise<void>;
  /** Ordinary UI preferences, independent of browser sign-ins and sessions. */
  preferences?: (update?: Record<string, string>) => Promise<Record<string, string>>;
  settings(enabled?: boolean): Promise<{ enabled: boolean; available: boolean }>;
  /** Linux's pre-window accessibility check; `null` when it found no problem. */
  startupAccessibilityNotice?: () => Promise<"off" | "unavailable" | null>;
  /** Reads the notice or re-runs the native lookup for its current episode. */
  proxyLookupNotice?: (retryId?: number) => Promise<ProxyLookupNoticeView | null>;
  quit(): Promise<void>;
  /** Moves the OS keyboard focus to the app's own window content (out of a native page view beside a prompt). */
  focusApp?: () => Promise<void>;
  /** Draws the native title bar dark or light like the app's theme (Windows; other hosts ignore it). */
  titleBar?: (dark: boolean) => Promise<void>;
  /** Receives actual closes and synchronizes the user's notification preference. */
  subscribe(onClose: () => void, notifications: boolean): Promise<() => void>;
  /** Lists the chats using the built-in browser while the window is hidden (the tray tooltip and its Pause and Stop
   * items) and receives the person's tray picks. Every call replaces the previous list. */
  browserUse?: (
    chats: readonly TrayBrowserChat[],
    onAction: (action: TrayBrowserAction) => void,
  ) => Promise<void>;
}

/** A chat using the built-in browser, as the tray lists it. */
export interface TrayBrowserChat {
  id: string;
  name: string;
}

/** The person's tray pick for one listed chat; the window carries it out with its own Pause and Stop. */
export type TrayBrowserAction =
  { action: "pause"; sessionId: string } | { action: "stop"; sessionId: string };
