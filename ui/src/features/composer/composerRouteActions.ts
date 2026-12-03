/**
 * The handler of the `ui/composer` UI-control route (the route and its actions are documented
 * in `composerRoutes.ts`), loaded on first use so the main bundle does not carry it.
 * Depends on: AppContext types, the composer store and actions, the composer model. Called by:
 * composerRoutes (dynamic import).
 * Invariants: bodies are validated (`invalidParams`); `sessionId` defaults to the selected session, else the
 * new-chat view's composer (`"new-chat"`: type, attach, access and model are held there, send starts the
 * session); no action exists here that the composer's UI does not offer. Core actions use the Debug API action
 * set; draft and context content retain their Debug API provenance. Inline loop and queue edits use the same
 * temporary state as typing, and a separate Save or Cancel action finishes them.
 */
import { pickChromeTab } from "./chromeTabs";
import { openBrowserTabs, usableBrowsers } from "./browserTabs";
import { NEW_CHAT } from "../../state/newChatKey";
import { pasteIntoDraft } from "../../state/composerPaste";
import { lineCount, pastesIn } from "./model/pastes";
import { UiControlError } from "../../state/uiControl";
import { requiredBodyObject } from "../../state/uiControlBody";
import type { App } from "../shell/AppContext";
import { configuredModeId, currentModeId } from "./model/access";
import { currentPick, modelChoices, newChatPick } from "./model/models";
import { queuedTurns, runningTurnId } from "./model/session";
import type { CodeRef } from "../files/model/context";

/** Optional display location, using the same absolute paths accepted by file links. */
function contextRef(value: unknown): CodeRef | undefined {
  if (value === undefined) return undefined;
  const ref = requiredBodyObject(value);
  const path = text(ref["path"], "ref.path");
  const start = ref["start"];
  const end = ref["end"];
  if (
    !/^(?:\/|[a-z]:[\\/]|\\\\)/i.test(path) ||
    typeof start !== "number" ||
    typeof end !== "number" ||
    !Number.isInteger(start) ||
    !Number.isInteger(end) ||
    start < 0 ||
    end < start ||
    (start === 0 && end !== 0)
  )
    throw new UiControlError(
      "invalidParams",
      "ref must name an absolute path and a line range (or 0, 0 for the whole file)",
    );
  return { path, start, end };
}

function text(value: unknown, name: string, allowEmpty = false): string {
  if (typeof value === "string" && (allowEmpty || value !== "")) return value;
  throw new UiControlError(
    "invalidParams",
    `${name} must be a ${allowEmpty ? "" : "non-empty "}string`,
  );
}

function bytesOf(base64: string): Uint8Array<ArrayBuffer> {
  let binary: string;
  try {
    binary = atob(base64);
  } catch {
    throw new UiControlError("invalidParams", "data must be base64");
  }
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

/** Runs one `ui/composer` request for `app`. */
export async function handleComposer(app: App, body: unknown): Promise<unknown> {
  const sessionOf = (input: Record<string, unknown>): string => {
    const given = input["sessionId"];
    if (typeof given === "string" && given !== "") return given;
    // with no session selected the composer on screen is the new-chat view's (`NEW_CHAT`).
    return app.shell.store.get().selected ?? NEW_CHAT;
  };
  const actionsOrFail = () => {
    // The Debug API's action set: every core call carries its origin and everything it writes into
    // the composer is marked as its content (including its origin), whoever sends it later.
    const actions = app.composer.debugApi;
    if (actions === null) throw new UiControlError("serverUnavailable", "the app has no core");
    return actions;
  };

  const read = (sessionId: string): unknown => {
    const s = app.composer.store.get();
    const entry = app.core?.store.get().sessions[sessionId];
    const state = entry?.state ?? null;
    const session = entry?.session;
    const isNew = sessionId === NEW_CHAT;
    const held = s.newChat;
    const pick = isNew
      ? newChatPick(s.config ?? undefined, held, s.defaultReasoning)
      : currentPick(entry?.runtime, session);
    const shell = app.shell.store.get();
    return {
      sessionId,
      // The new-chat view: its folder chip, whether Send asked for a folder, the held picks' author.
      ...(isNew
        ? {
            newChat: {
              folder: shell.newFolder,
              folderBy: shell.newFolderBy,
              askFolder: held.askFolder,
              heldBy: held.by,
            },
          }
        : {}),
      draft: s.drafts[sessionId] ?? "",
      pastes: pastesIn(s.drafts[sessionId] ?? "", s.pastes[sessionId] ?? []).map((item) => ({
        ...item,
        lines: lineCount(item.text),
      })),
      context: (s.context[sessionId] ?? []).map((c) => ({
        id: c.id,
        label: c.label,
        source: c.source,
        text: c.text,
        by: c.by,
        ...(c.ref === undefined ? {} : { ref: c.ref }),
      })),
      images: (s.images[sessionId] ?? []).map((i) => ({
        id: i.id,
        name: i.name,
        mimeType: i.mimeType,
        bytes: i.bytes,
      })),
      sending: s.sending[sessionId] === true,
      compacting: s.compacting[sessionId] === true,
      browsers: usableBrowsers(app.core?.store.get().chromeControl),
      chromePicker: s.chromePicker?.sessionId === sessionId ? s.chromePicker : null,
      chromeState:
        app.core?.store.get().chromeControl?.work.find((row) => row.sessionId === sessionId)
          ?.state ?? null,
      note: s.notes[sessionId] ?? null,
      running: runningTurnId(state, session),
      queue: queuedTurns(state),
      mode: isNew
        ? (held.mode ?? configuredModeId(s.config ?? undefined))
        : currentModeId(entry?.runtime, session, entry?.accessMode),
      model: pick.alias,
      effort: pick.effort,
      menu: s.menu?.sessionId === sessionId ? s.menu.kind : null,
      rewind: s.rewind?.sessionId === sessionId ? s.rewind : null,
      // the pid of another Vibe process holding this session (the composer is read-only), else null.
      heldByPid: isNew ? null : (app.core?.store.get().held[sessionId] ?? null),
    };
  };

  const act = async (input: Record<string, unknown>): Promise<unknown> => {
    const action = input["action"] ?? "read";
    const sessionId = sessionOf(input);
    const actions = actionsOrFail();
    switch (action) {
      case "read":
        await actions.prepareSession(sessionId);
        return read(sessionId);
      case "chromeTabs":
      case "browserTabs": {
        const browser = input["browser"];
        const browsers = usableBrowsers(app.core?.store.get().chromeControl);
        if (browser !== undefined && !browsers.some((name) => name === browser))
          throw new UiControlError("invalidParams", "browser must name a usable browser");
        await openBrowserTabs(
          app,
          sessionId,
          "debug-api",
          browsers.find((name) => name === browser),
        );
        return read(sessionId);
      }
      case "chromeTab": {
        const tabId = input["tabId"];
        if (typeof tabId !== "number" || !Number.isSafeInteger(tabId) || tabId < 0)
          throw new UiControlError("invalidParams", "tabId must be a tab identity");
        await pickChromeTab(
          app,
          sessionId,
          { profileId: text(input["profileId"], "profileId"), tabId },
          "debug-api",
        );
        return read(sessionId);
      }
      case "chromeTabsClose":
        app.composer.setChromePicker(null);
        return read(sessionId);
      case "type":
        app.composer.setDraftFromDebugApi(sessionId, text(input["text"], "text", true));
        return read(sessionId);
      case "loopEdit": {
        const loopId = text(input["loopId"], "loopId");
        const prompt =
          input["prompt"] === undefined ? undefined : text(input["prompt"], "prompt", true);
        const interval =
          input["interval"] === undefined ? undefined : text(input["interval"], "interval", true);
        if (prompt === undefined && interval === undefined)
          throw new UiControlError("invalidParams", "prompt or interval is required");
        const edit = app.composer.store.get().loopEdits[sessionId];
        const field = document.getElementById(`loop-prompt-${sessionId}`);
        if (edit?.row.id !== loopId || !(field instanceof HTMLTextAreaElement))
          throw new UiControlError("notFound", "the loop edit is not open in this chat");
        if (field.readOnly) throw new UiControlError("denied", "the loop edit is saving");
        app.composer.setLoopEdit(sessionId, {
          ...edit,
          prompt: prompt ?? edit.prompt,
          interval: interval ?? edit.interval,
        });
        return read(sessionId);
      }
      case "queueEditField": {
        const queueItemId = text(input["queueItemId"], "queueItemId");
        const value = text(input["text"], "text", true);
        const editing = app.composer.store.get().editingBySession[sessionId];
        const field = [
          ...document.querySelectorAll<HTMLTextAreaElement>(
            '[data-testid="composer.queue-edit-field"]',
          ),
        ].find(
          (node) =>
            node.dataset["itemId"] === queueItemId &&
            node.closest('[data-testid="composer.region"]')?.getAttribute("data-session-id") ===
              sessionId,
        );
        if (editing?.queueItemId !== queueItemId || field === undefined)
          throw new UiControlError("notFound", "the queue edit is not open in this chat");
        if (field.readOnly || field.disabled)
          throw new UiControlError("denied", "the queue edit is read-only");
        app.composer.setEditing({
          ...editing,
          text: value,
          by: "debug-api",
        });
        return read(sessionId);
      }
      case "paste": {
        const value = text(input["text"], "text", true);
        const draft = app.composer.store.get().drafts[sessionId] ?? "";
        const start = input["start"] ?? draft.length;
        const end = input["end"] ?? start;
        if (
          typeof start !== "number" ||
          typeof end !== "number" ||
          !Number.isInteger(start) ||
          !Number.isInteger(end) ||
          start < 0 ||
          end < start ||
          end > draft.length
        )
          throw new UiControlError("invalidParams", "start and end must name a range in the draft");
        pasteIntoDraft(app.composer, sessionId, value, start, end, "debug-api");
        return read(sessionId);
      }
      case "send": {
        const mode = input["mode"] ?? "send";
        if (mode !== "send" && mode !== "steer" && mode !== "queue") {
          throw new UiControlError("invalidParams", "mode must be send, steer or queue");
        }
        const outcome = await actions.send(sessionId, mode);
        // From the new-chat view, `outcome.started` names the session the send created.
        return {
          outcome: { ...outcome, result: undefined },
          ...requiredBodyObject(read(sessionId)),
        };
      }
      case "insertContext": {
        const ref = contextRef(input["ref"]);
        actions.insertContext(sessionId, {
          label: text(input["label"], "label"),
          source: text(input["source"], "source"),
          text: text(input["text"], "text"),
          ...(ref === undefined ? {} : { ref }),
        });
        return read(sessionId);
      }
      case "attachImage": {
        const name = text(input["name"], "name");
        const file = new File([bytesOf(text(input["data"], "data"))], name);
        const added = await actions.attachFiles(sessionId, [file]);
        return { added, ...requiredBodyObject(read(sessionId)) };
      }
      case "stop":
        return { stopped: await actions.stop(sessionId) };
      case "retry": {
        const extra = typeof input["instructions"] === "string" ? input["instructions"] : "";
        return { outcome: { ...(await actions.retry(sessionId, extra)), result: undefined } };
      }
      case "slash": {
        const args = typeof input["args"] === "string" ? input["args"] : "";
        return { outcome: await actions.runCommand(sessionId, text(input["name"], "name"), args) };
      }
      case "access":
        // Answers the composer as it then reads (like `model`), so a held new-chat pick is visible at once.
        return {
          ok: await actions.setAccess(sessionId, text(input["mode"], "mode")),
          ...requiredBodyObject(read(sessionId)),
        };
      case "model": {
        const alias = input["alias"] === undefined ? undefined : text(input["alias"], "alias");
        const effort = typeof input["effort"] === "string" ? input["effort"] : undefined;
        if (alias !== undefined) {
          // Refresh the same source opening the window's chooser reads, without opening its menu.
          const isNew = sessionId === NEW_CHAT;
          const loaded = isNew ? await actions.loadConfig() : await actions.loadRuntime(sessionId);
          if (!loaded)
            throw new UiControlError(
              "serverUnavailable",
              "the offered models could not be read; try again when the model chooser is available",
            );
          const source = isNew
            ? (app.composer.store.get().config ?? undefined)
            : app.core?.store.get().sessions[sessionId]?.runtime;
          if (
            !modelChoices(source).some((model) => model.alias === alias && model.waiting !== true)
          )
            throw new UiControlError(
              "invalidParams",
              `model alias ${alias} is not offered in the model chooser; choose an offered alias`,
            );
        }
        return {
          ok: await actions.pickModel(sessionId, alias, effort),
          ...requiredBodyObject(read(sessionId)),
        };
      }
      case "queueEdit":
        return {
          ok: await actions.replaceQueued(
            sessionId,
            text(input["queueItemId"], "queueItemId"),
            text(input["text"], "text"),
          ),
        };
      case "queueRemove":
        return {
          ok: await actions.removeQueued(sessionId, text(input["queueItemId"], "queueItemId")),
        };
      case "rewind": {
        const entryId = text(input["entryId"], "entryId");
        await actions.openRewind(sessionId, entryId, "");
        const confirm = input["confirm"];
        if (confirm === "here" || confirm === "new") {
          return {
            ok: await actions.confirmRewind(confirm === "new"),
            selected: app.shell.store.get().selected,
          };
        }
        return read(sessionId);
      }
      case "rewindClose":
        actions.closeRewind();
        return read(sessionId);
      case "branch":
        return { branch: await actions.branch(sessionId, text(input["entryId"], "entryId")) };
      default:
        throw new UiControlError(
          "invalidParams",
          `unknown action ${typeof action === "string" ? action : "(not a string)"}`,
        );
    }
  };

  return act(requiredBodyObject(body));
}
