/**
 * Updates: the UI side of the host's update flow (notify, download, then ask). The flow itself
 * (state machine, signature check, consent) lives in Rust (`vw_host::update_flow`); this module mirrors its view
 * in a store, turns it into the words the notice and the Settings section show, and sends the user's clicks.
 * Depends on: createStore, toastStore, protocol/client types. Called by: createApp (wiring), useShellWiring
 * (starts the stream), UpdateNotice, UpdateSettings, updatesRoutes.
 * Invariants:
 * - The UI never decides whether an update installs: "Install and restart" only asks the host, which refuses
 *   without a recorded agreement. Every call is the window's, also for a Debug API UI-control request (the
 *   request clicks the same buttons; no dialog either way).
 * - A build without an update channel (`subscribe` answers false) shows nothing: `available` stays false.
 * - "Later" hides the notice for the current state of one version only; a new state (downloaded, failed) shows
 *   it again.
 * - A failed check alone (offline) is not shown as a banner: only Settings mentions it.
 * - A version that needs a newer system (`osTooOld`) is shown with the reason and a new check, never a download.
 */
import type { CoreClient, UpdateView } from "../protocol/client/types";
import { toCallError } from "../protocol/client/types";
import { createStore } from "./createStore";
import { readFailedText } from "./readFailed";
import type { Toasts } from "./toastStore";

/** What the notice shows for a view, or `null` when it shows nothing. */
export interface NoticeModel {
  /** `ready` and `failed` ask for attention; the rest inform. */
  tone: "info" | "ask" | "error";
  headline: string;
  /** Short release notes or a hint. */
  detail: string | null;
  /** 0..1 while downloading with a known size; `null` otherwise. */
  progress: number | null;
  actions: readonly NoticeAction[];
  /** Identifies this state of this version, for "Later". */
  key: string;
}

/** A button of the notice or the Settings section. */
export type NoticeAction = "download" | "install" | "openReleasePage" | "retry" | "later";

const NOTES_MAX = 200;

const BLOCKED_COPY = {
  macosTranslocated: {
    headline: "Move Vibe Work to Applications to update.",
    detail:
      "This copy is running from a temporary read-only location. Move Vibe Work into Applications, then open it from there to update.",
    keyPrefix: "move",
  },
  macosReadOnly: {
    headline: "Vibe Work cannot update from a read-only location.",
    detail:
      "This copy is in a read-only location and cannot be replaced here. Move Vibe Work into Applications or another writable folder, then open it from there to update.",
    keyPrefix: "readonly",
  },
} as const;

function blockedEntry(mode: UpdateView["mode"]) {
  return mode === "macosTranslocated" || mode === "macosReadOnly" ? BLOCKED_COPY[mode] : null;
}

/** Short reason shown on disabled Download/Install controls when macOS blocks an in-place update. */
export function blockedReason(view: UpdateView): string | null {
  return blockedEntry(view.mode)?.detail ?? null;
}

/** Headline, detail and dismissal key prefix when a macOS location cannot update an offered/ready/failed release. */
function blockedLocationText(view: UpdateView) {
  const entry = blockedEntry(view.mode);
  if (entry === null) return null;
  const activeOffer =
    view.phase.type === "available" ||
    view.phase.type === "ready" ||
    (view.phase.type === "failed" && view.phase.stage !== "check");
  return activeOffer ? entry : null;
}

/**
 * The host the "Open release page" button goes to, shown beside it: the user sees where the
 * system browser will open before clicking. The host builds the link from the official repository only
 * (`vw_host::update_flow::release_page_for`); `null` for no link or a value that is not an absolute URL.
 */
export function releasePageHost(releasePage: string | null): string | null {
  if (releasePage === null) return null;
  try {
    const host = new URL(releasePage).host;
    return host === "" ? null : host;
  } catch {
    return null;
  }
}

function firstNotes(notes: string | null): string | null {
  if (notes === null) return null;
  const line = notes
    .split("\n")
    .map((l) => l.trim())
    .find((l) => l !== "");
  if (line === undefined) return null;
  return line.length > NOTES_MAX ? `${line.slice(0, NOTES_MAX - 1)}…` : line;
}

/**
 * Why the offered version is not downloaded on this system, as headline and the next step. Each system in its own
 * words: macOS by version, Windows by build (`10.0.19045`), Linux by the C library (glibc) the new version needs.
 */
function osTooOldText(phase: Extract<UpdateView["phase"], { type: "osTooOld" }>): {
  headline: string;
  detail: string;
} {
  const { version, os, minimum, current } = phase;
  switch (os) {
    case "macOS":
      return {
        headline: `Vibe Work ${version} needs macOS ${minimum} or later.`,
        detail: `This Mac has macOS ${current}. Update macOS in System Settings, then check for updates again.`,
      };
    case "Windows":
      return {
        headline: `Vibe Work ${version} needs Windows build ${minimum} or later.`,
        detail: `This computer has build ${current}. Update Windows, then check for updates again.`,
      };
    case "Linux":
      return {
        headline: `Vibe Work ${version} needs a newer Linux system (glibc ${minimum} or later; this computer has ${current}).`,
        detail: "Update your system, then check again.",
      };
    default:
      return {
        headline: `Vibe Work ${version} needs ${os} ${minimum} or later.`,
        detail: `This computer has ${os} ${current}. Update ${os}, then check for updates again.`,
      };
  }
}

/** True while a Vibe Work update is on its way: offered, downloading, ready or installing (not a failure). */
export function offersUpdate(view: UpdateView | null): boolean {
  return (
    view !== null &&
    ["available", "downloading", "ready", "installing", "restarting"].includes(view.phase.type)
  );
}

/** The notice for `view`; plain words. `null` for idle, checking, a failed check, and the install in progress. */
export function noticeFor(view: UpdateView): NoticeModel | null {
  const phase = view.phase;
  const blocked = blockedLocationText(view);
  if (blocked !== null)
    return {
      tone: "info",
      headline: blocked.headline,
      detail: blocked.detail,
      progress: null,
      actions: view.releasePage === null ? ["later"] : ["openReleasePage", "later"],
      key: `${blocked.keyPrefix}:${phase.type}:${"version" in phase ? (phase.version ?? "") : ""}`,
    };
  const linkOnly = view.mode === "linkOnly";
  switch (phase.type) {
    case "available":
      return {
        tone: "info",
        headline: `Vibe Work ${phase.version} is available.`,
        detail: linkOnly
          ? "Vibe Work does not update this copy itself. Download the new version from the release page and install it the way you installed this one."
          : (firstNotes(phase.notes) ?? "You chose to be asked before updates download."),
        progress: null,
        actions: linkOnly
          ? view.releasePage === null
            ? ["later"]
            : ["openReleasePage", "later"]
          : ["download", "later"],
        key: `available:${phase.version}`,
      };
    case "osTooOld":
      return {
        tone: "info",
        ...osTooOldText(phase),
        progress: null,
        actions: ["retry", "later"],
        key: `osTooOld:${phase.version}:${phase.current}`,
      };
    case "downloading":
      return {
        tone: "info",
        headline: `Downloading Vibe Work ${phase.version}…`,
        detail: "Nothing is installed until you say so.",
        progress:
          phase.total !== null && phase.total > 0
            ? Math.min(1, phase.received / phase.total)
            : null,
        actions: [],
        key: `downloading:${phase.version}`,
      };
    case "ready":
      return {
        tone: "ask",
        headline: `Vibe Work ${phase.version} is ready to install.`,
        detail:
          "Vibe Work will restart. Your chats and unsent drafts are kept; a turn that is running is interrupted.",
        progress: null,
        actions: ["install", "later"],
        key: `ready:${phase.version}`,
      };
    case "installing":
      return {
        tone: "info",
        headline: `Installing Vibe Work ${phase.version}…`,
        detail: null,
        progress: null,
        actions: [],
        key: `installing:${phase.version}`,
      };
    case "restarting":
      return {
        tone: "info",
        headline: `Vibe Work ${phase.version} is installed. Restarting…`,
        detail: null,
        progress: null,
        actions: [],
        key: `restarting:${phase.version}`,
      };
    case "failed":
      if (phase.stage === "check") return null;
      return {
        tone: "error",
        headline:
          phase.stage === "download"
            ? "The update could not be downloaded."
            : "The update could not be installed.",
        detail: phase.error,
        progress: null,
        actions: ["retry", "later"],
        key: `failed:${phase.stage}:${phase.version ?? ""}`,
      };
    default:
      return null;
  }
}

/** One line for Settings: what is going on, including a failed check. */
export function statusLine(view: UpdateView): string {
  const blocked = blockedLocationText(view);
  if (blocked !== null) return `${blocked.headline} ${blocked.detail}`;
  const phase = view.phase;
  switch (phase.type) {
    case "idle":
      return view.lastChecked === null
        ? `Vibe Work ${view.current}. Not checked yet in this run.`
        : `Vibe Work ${view.current} is up to date.`;
    case "checking":
      return "Checking for updates…";
    case "available":
      return `Version ${phase.version} is available.`;
    case "osTooOld": {
      const text = osTooOldText(phase);
      return `${text.headline} ${text.detail}`;
    }
    case "downloading":
      return `Downloading version ${phase.version}…`;
    case "ready":
      return `Version ${phase.version} is downloaded and ready to install.`;
    case "installing":
      return `Installing version ${phase.version}…`;
    case "restarting":
      return `Version ${phase.version} is installed. Restarting…`;
    case "failed":
      return `${phase.stage === "check" ? "Could not check for updates" : "Update failed"}: ${phase.error}`;
  }
}

/** The state the views read. */
export interface UpdatesState {
  /** This build has an update channel. */
  available: boolean;
  view: UpdateView | null;
  /** The notice key the user dismissed with "Later". */
  dismissed: string | null;
  /** Why a build whose update channel was refused makes no update check; `null` otherwise. */
  offReason: string | null;
  /** The first read of the update channel failed, so Settings says so with a Try again; `null` otherwise. */
  readError: string | null;
}

/** Creates the updates controller. */
export function createUpdates(options: { client: CoreClient; toasts: Toasts }) {
  const { client, toasts } = options;
  const store = createStore<UpdatesState>({
    available: false,
    view: null,
    dismissed: null,
    offReason: null,
    readError: null,
  });
  let started = false;
  // The stream is open: a Try again then only reads the reason again.
  let subscribed = false;

  async function run(step: () => Promise<void>): Promise<void> {
    try {
      await step();
    } catch (thrown) {
      const error = toCallError(thrown).error;
      // A declined native dialog is the user's answer, not a failure.
      if (error.code !== "confirmationDeclined")
        toasts.push({ kind: "error", bellKind: "failure", text: error.message });
      throw thrown;
    }
  }

  /**
   * A build whose channel was refused says why in Settings instead of hiding updates without a word. A failed read of
   * the reason says that instead (and keeps a reason read before), so the section never vanishes silently.
   */
  async function readOffReason(): Promise<void> {
    if (client.updates.offReason === undefined) return;
    try {
      const offReason = await client.updates.offReason();
      store.set((s) => ({ ...s, offReason, readError: null }));
    } catch (thrown) {
      store.set((s) => ({
        ...s,
        readError: readFailedText("why update checks are off", thrown),
      }));
    }
  }

  /** Starts the view stream once; resolves to whether this build has an update channel. */
  async function start(): Promise<boolean> {
    if (started) return store.get().available;
    started = true;
    try {
      const available = await client.updates.subscribe((view) => {
        store.set((s) => ({ ...s, view }));
      });
      subscribed = true;
      store.set((s) => ({ ...s, available, readError: null }));
      if (!available) await readOffReason();
      return available;
    } catch (thrown) {
      // The next start may try again; Settings says the read failed and offers it.
      started = false;
      store.set((s) => ({ ...s, readError: readFailedText("the update status", thrown) }));
      return false;
    }
  }

  return {
    store,
    start,
    /** "Try again" after a failed first read (of the stream, or of the reason a refused channel is off). */
    retry: async (): Promise<boolean> => {
      if (!subscribed) return start();
      await readOffReason();
      return store.get().available;
    },
    /** "Later": hides the notice for its current state. */
    dismiss(): void {
      const view = store.get().view;
      const notice = view === null ? null : noticeFor(view);
      if (notice !== null) store.set((s) => ({ ...s, dismissed: notice.key }));
    },
    check: () => run(() => client.updates.check()),
    download: () => run(() => client.updates.download()),
    install: () => run(() => client.updates.install()),
    setAutoDownload: (enabled: boolean) => run(() => client.updates.setAutoDownload(enabled)),
    openReleasePage: () => run(() => client.updates.openReleasePage()),
  };
}

/** The updates controller of one app. */
export type Updates = ReturnType<typeof createUpdates>;
