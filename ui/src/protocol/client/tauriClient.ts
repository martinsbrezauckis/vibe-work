/**
 * The real app's client: Tauri `invoke` for commands and a Tauri `Channel` for the event stream.
 * A Channel (ordered, built for streaming) is used instead of global events: Tauri's own docs say
 * events are not meant for throughput, and ten agents streaming is the design load. It also
 * needs no event permission in the capability.
 * Depends on: @tauri-apps/api, ./types. Called by: ./select.
 * Invariants: the commands called here are exactly the ones the capability grants
 * (`app/capabilities/main.json`); nothing else is invoked.
 */
import { Channel, invoke } from "@tauri-apps/api/core";

import { flushPreferences } from "../../state/persist";
import type { Command, CommandResult, CoreEvent, PagesResult, SessionExportView } from "../core";
import {
  type CliSharingView,
  type ConfigFileOpened,
  type CoreClient,
  type DocumentsPicked,
  type PickedFile,
  type HandOverView,
  type HostEvent,
  type InactiveChatHintView,
  type SendToView,
  type TerminalChunkHandler,
  type TerminalStream,
  type TrayBrowserAction,
  type UpdateView,
  type UiControlReply,
  type UiControlRequest,
  toCallError,
} from "./types";

declare global {
  interface Window {
    __VW_CUT_DOCUMENT?: string;
  }
}

function requireCutGesture(gesture?: Event): void {
  if (gesture?.isTrusted !== true) {
    throw new Error("Use the ShellX Cut buttons in the Vibe Work window.");
  }
}

async function call<T>(name: string, args: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(name, args);
  } catch (thrown) {
    throw toCallError(thrown);
  }
}

/**
 * This page load's id, sent with every core command: a command the replaced document sent just before a reload keeps
 * that document's native-placement generation in the host (`HostHandle::document_generation`), so it never places a
 * page over the new document.
 */
const DOCUMENT = Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) =>
  b.toString(16).padStart(2, "0"),
).join("");

/** True when running inside the Tauri webview. */
export function insideTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** The Tauri-backed client. */
export function createTauriClient(): CoreClient {
  return {
    kind: "tauri",
    desktop: {
      async subscribeFocus(onFocus) {
        const channel = new Channel<boolean>();
        channel.onmessage = onFocus;
        await call<null>("desktop_focus_subscribe", { focused: channel });
        return () => {
          channel.onmessage = () => undefined;
        };
      },
      async shellxCut(action, gesture, offer) {
        if (action === "download" || action === "start") requireCutGesture(gesture);
        return call("desktop_shellx_cut", {
          doc: window.__VW_CUT_DOCUMENT ?? null,
          action,
          offer: offer ?? null,
        });
      },
      async shellxCutConnector(action, gesture) {
        if (action !== "state") requireCutGesture(gesture);
        return call("desktop_shellx_cut_connector", {
          doc: window.__VW_CUT_DOCUMENT ?? null,
          action,
        });
      },
      attention: (count) => call("desktop_attention", { count }),
      preferences: (update) => call("desktop_preferences", { update: update ?? null }),
      settings: (enabled) => call("desktop_settings", { enabled: enabled ?? null }),
      startupAccessibilityNotice: () => call("desktop_startup_accessibility_notice", {}),
      proxyLookupNotice: (retryId) => call("proxy_lookup_notice", { retryId: retryId ?? null }),
      async quit() {
        await flushPreferences();
        await call<null>("app_quit", {});
      },
      focusApp: async () => {
        await call<null>("desktop_focus_app", {});
      },
      titleBar: async (dark) => {
        await call<null>("desktop_title_bar", { dark });
      },
      async browserUse(chats, onAction) {
        const channel = new Channel<TrayBrowserAction>();
        channel.onmessage = onAction;
        await call<null>("desktop_browser_use", { chats, actions: channel });
      },
      async subscribe(onClose, notifications) {
        const channel = new Channel<null>();
        channel.onmessage = onClose;
        await call<null>("desktop_subscribe", { closing: channel, notifications });
        return () => {
          channel.onmessage = () => undefined;
        };
      },
    },
    // Every command is the window's: nothing here can claim the Debug API origin (`app/src/commands.rs`).
    execute: (command: Command) => call<CommandResult>("core_execute", { command, doc: DOCUMENT }),
    async subscribe(onEvent) {
      const channel = new Channel<CoreEvent>();
      channel.onmessage = onEvent;
      await call<null>("core_subscribe", { events: channel });
      return () => {
        channel.onmessage = () => undefined;
      };
    },
    uiControl: {
      next: (waitMs) => call<UiControlRequest | null>("ui_control_next", { waitMs }),
      async reply(reply: UiControlReply) {
        await call<boolean>("ui_control_reply", { reply });
      },
    },
    pickFolder: (purpose = "work") => call<string | null>("pick_folder", { purpose }),
    pickDocuments: () => call<DocumentsPicked>("pick_documents", {}),
    pickAttachments: () => call<PickedFile[]>("pick_attachments", {}),
    pickCertificate: () => call<string | null>("pick_certificate", {}),
    pickLibraryFiles: (libraryId: string) =>
      call<CommandResult>("pick_library_files", { libraryId }),
    exportPage: (sessionId: string, path: string) =>
      call<PagesResult | null>("export_page", { sessionId, path }),
    exportSession: (sessionId: string) =>
      call<SessionExportView | null>("export_session", { sessionId }),
    savePicture: (png: string) => call<string | null>("save_picture", { png }),
    async revealFolder(path) {
      await call<null>("reveal_folder", { path });
    },
    // No argument: the core names the file.
    openConfigFile: () => call<ConfigFileOpened>("open_config_file", {}),
    async openVaultFolder() {
      await call<null>("open_vault_folder", {});
    },
    async openLink(url) {
      await call<null>("open_link", { url });
    },
    async openMailLink(url) {
      await call<null>("open_mail_link", { url });
    },
    async notifyOs(notification) {
      await call<null>("notify_session", { request: notification });
    },
    async dismissOs(notificationId) {
      await call<null>("dismiss_notification", { notificationId });
    },
    showPrompt: (askId: string) => call<boolean>("show_prompt", { askId }),
    async onHostEvent(onEvent) {
      const channel = new Channel<HostEvent>();
      channel.onmessage = onEvent;
      await call<null>("host_subscribe", { events: channel });
      return () => {
        channel.onmessage = () => undefined;
      };
    },
    handOver: {
      async subscribe(onWaiting) {
        const channel = new Channel<null>();
        channel.onmessage = () => {
          onWaiting();
        };
        await call<null>("hand_over_subscribe", { events: channel });
        return () => {
          channel.onmessage = () => undefined;
        };
      },
      take: () => call<HandOverView[]>("hand_over_take", {}),
      shown: async (batches) => {
        await call<HandOverView[]>("hand_over_take", { shown: [...batches] });
      },
    },
    sendTo: (request) => call<SendToView>("send_to", { request }),
    cliSharing: (share) => call<CliSharingView>("cli_sharing", { share: share ?? null }),
    inactiveChatHint: () => call<InactiveChatHintView | null>("cli_sharing", { hintOnly: true }),
    async setDebugApi(enabled) {
      await call<null>("debug_api_set", { enabled });
    },
    debugApiTokenItem: (rotate) => call<string | null>("debug_api_token_item", { rotate }),
    attachTerminal: attachTauriTerminal,
    updates: {
      async subscribe(onView) {
        const channel = new Channel<UpdateView>();
        channel.onmessage = onView;
        return call<boolean>("update_subscribe", { events: channel });
      },
      offReason: () => call<string | null>("update_off_reason", {}),
      async check() {
        await call<null>("update_check", {});
      },
      async download() {
        await call<null>("update_download", {});
      },
      async install() {
        await call<null>("update_install", {});
      },
      async setAutoDownload(enabled) {
        await call<null>("update_set_auto_download", { enabled });
      },
      async openReleasePage() {
        await call<null>("update_open_release_page", {});
      },
    },
  };
}

/** What `terminal_attach` answers (`vw_host::TerminalAttached`). */
interface Attached {
  viewer: number;
  start: number;
  end: number;
}

/**
 * Attaches through `terminal_attach`: raw bytes arrive on a Channel as `ArrayBuffer`s (the replay
 * may arrive before the command resolves, so acknowledgements wait for the viewer id).
 */
async function attachTauriTerminal(
  terminalId: string,
  onChunk: TerminalChunkHandler,
): Promise<TerminalStream> {
  let viewer: number | null = null;
  let pending = 0;
  let open = true;
  const ack = (bytes: number): void => {
    if (!open) return;
    if (viewer === null) {
      pending += bytes;
      return;
    }
    void call<null>("terminal_ack", { terminalId, viewer, bytes }).catch(() => undefined);
  };
  const channel = new Channel<ArrayBuffer>();
  channel.onmessage = (buffer) => {
    if (!open) return;
    const chunk = new Uint8Array(buffer);
    onChunk(chunk, () => {
      ack(chunk.byteLength);
    });
  };
  const attached = await call<Attached>("terminal_attach", { terminalId, output: channel });
  viewer = attached.viewer;
  if (pending > 0) {
    const bytes = pending;
    pending = 0;
    ack(bytes);
  }
  return {
    detach() {
      if (!open) return;
      open = false;
      channel.onmessage = () => undefined;
      void call<null>("terminal_detach", { terminalId, viewer: attached.viewer }).catch(
        () => undefined,
      );
    },
  };
}
