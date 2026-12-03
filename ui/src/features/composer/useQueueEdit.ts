/** Owns the visible queue editor's server lock and keeps its draft per chat. */
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { Composer } from "../../state/composer";
import type { CoreController } from "../../state/coreStore";
import { announce } from "../../state/announcer";
import { requestComposerFocus } from "../../state/composerFocus";
import { toCallError } from "../../protocol/client/types";
import { TEXT, wording } from "../../vocabulary";
import type { QueuedTurn } from "./model/session";

type Edit = { sessionId: string; queueItemId: string; text: string };
type Lock = { sessionId: string; queueItemId: string; editId: string };
const releases = new WeakMap<CoreController, Map<string, Promise<boolean>>>();

function remember(core: CoreController, sessionId: string, pending: Promise<boolean>): void {
  let sessions = releases.get(core);
  if (sessions === undefined) {
    sessions = new Map();
    releases.set(core, sessions);
  }
  sessions.set(sessionId, pending);
}
function releaseEdit(core: CoreController, lock: Lock, note: () => void): Promise<boolean> {
  const pending = (async () => {
    try {
      await core.run({
        type: "call",
        method: "session/turn/queue/edit/cancel",
        params: { sessionId: lock.sessionId, queueItemId: lock.queueItemId, editId: lock.editId },
      });
      return true;
    } catch {
      note();
      return false;
    }
  })();
  remember(core, lock.sessionId, pending);
  return pending;
}

/** An editor lock belongs to the mounted chat. Leaving cancels the edit. */
export function useQueueEdit(
  sessionId: string,
  core: CoreController | null,
  composer: Composer,
  editing: Edit | null,
  queued: readonly QueuedTurn[],
  running: boolean,
  ready: boolean,
  heldQueueId: string | null,
) {
  const [opening, setOpening] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState(false);
  const [ended, setEnded] = useState(false);
  const [locked, setLocked] = useState(false);
  const mounted = useRef(false);
  const active = useRef<Lock | null>(null);
  const pending = useRef(false);
  const pendingOpen = useRef<Promise<boolean> | null>(null);
  const inSave = useRef(false);
  const inflight = useRef<{ done: Promise<boolean> } | null>(null);
  const previousRunning = useRef(running);
  const retry = useRef<{ text: string; key: string } | null>(null);
  const latest = useRef({ editing, queued });
  useLayoutEffect(() => {
    latest.current = { editing, queued };
  }, [editing, queued]);
  const seenHeld = useRef<string | null>(null);
  const isMounted = useCallback(() => mounted.current, []);
  const call = useCallback(
    (operation: string, lock: Lock) => {
      if (core === null) return Promise.reject(new Error("Core unavailable"));
      return core.run({
        type: "call",
        method: `session/turn/queue/edit/${operation}`,
        params: { sessionId: lock.sessionId, queueItemId: lock.queueItemId, editId: lock.editId },
      });
    },
    [core],
  );
  const number = useCallback(
    (id: string) =>
      String(
        Math.max(
          0,
          latest.current.queued.findIndex((x) => x.id === id),
        ) + 1,
      ),
    [],
  );
  const say = useCallback(
    (template: string, id: string) => {
      announce(wording(template, { n: number(id) }));
    },
    [number],
  );
  const returnFocus = useCallback(
    (id: string) => {
      requestAnimationFrame(() => {
        const row = Array.from(document.querySelectorAll<HTMLElement>(".queue-item")).find(
          (element) => element.dataset["queueId"] === id,
        );
        const button = row?.querySelector<HTMLButtonElement>(
          '[data-testid="composer.composer-parts-on-edit"]',
        );
        if (button === null || button === undefined) requestComposerFocus(sessionId);
        else button.focus();
      });
    },
    [sessionId],
  );
  const open = useCallback(
    async (item: QueuedTurn, text: string, restored: boolean) => {
      if (pending.current || active.current !== null || core === null) return;
      pending.current = true;
      let finishOpen: (ok: boolean) => void = () => undefined;
      pendingOpen.current = new Promise<boolean>((resolve) => {
        finishOpen = resolve;
      });
      setOpening(item.id);
      const lock = {
        sessionId,
        queueItemId: item.id,
        editId: crypto.randomUUID(),
      };
      let requested = false;
      try {
        const earlier = releases.get(core)?.get(sessionId);
        if (earlier !== undefined && !(await earlier))
          throw new Error("Earlier edit could not be released");
        if (earlier !== undefined && releases.get(core)?.get(sessionId) === earlier)
          releases.get(core)?.delete(sessionId);
        if (!isMounted()) return;
        if (restored && latest.current.editing?.queueItemId !== item.id) return;
        requested = true;
        await call("start", lock);
        if (!isMounted()) {
          finishOpen(
            await releaseEdit(core, lock, () => {
              composer.note(sessionId, TEXT.queueEditCancelError);
            }),
          );
          return;
        }
        active.current = lock;
        setLocked(true);
        composer.setEditing({ sessionId, queueItemId: item.id, text });
        setEnded(false);
        setError(false);
        finishOpen(true);
        say(
          restored ? TEXT.queueEditRestoredAnnouncement : TEXT.queueEditStartedAnnouncement,
          item.id,
        );
      } catch (thrown) {
        const code = toCallError(thrown).error.code;
        const uncertainStart =
          requested && ["timeout", "internal", "serverUnavailable"].includes(code);
        if (
          requested &&
          (!mounted.current || ["timeout", "internal", "serverUnavailable"].includes(code))
        )
          finishOpen(
            await releaseEdit(core, lock, () => {
              composer.note(sessionId, TEXT.queueEditCancelError);
            }),
          );
        else finishOpen(true);
        if (mounted.current) {
          if (
            toCallError(thrown).error.code === "notFound" ||
            toCallError(thrown).error.serverCode === "not_found" ||
            !latest.current.queued.some((queuedItem) => queuedItem.id === item.id)
          ) {
            if (restored) {
              composer.restoreQueueEdit(sessionId, text, item.id, { operation: lock.editId });
              composer.note(
                sessionId,
                "This queued message is no longer waiting. Your edit is in the message box.",
              );
            } else composer.note(sessionId, TEXT.queueEditGone);
          } else
            composer.note(
              sessionId,
              uncertainStart ? TEXT.queueEditReleaseUnknown : TEXT.queueEditOpenError,
            );
        }
      } finally {
        finishOpen(true);
        pending.current = false;
        pendingOpen.current = null;
        if (mounted.current) setOpening(null);
      }
    },
    [call, composer, core, isMounted, say, sessionId],
  );
  useEffect(() => {
    mounted.current = true;
    const release = () => {
      mounted.current = false;
      composer.clearEditing(sessionId);
      if (pending.current && core !== null && pendingOpen.current !== null)
        remember(core, sessionId, pendingOpen.current);
      const lock = active.current;
      if (inSave.current && core !== null && inflight.current !== null)
        remember(core, sessionId, inflight.current.done);
      if (lock !== null && !inSave.current) {
        active.current = null;
        if (core !== null)
          void releaseEdit(core, lock, () => {
            composer.note(sessionId, TEXT.queueEditCancelError);
          });
      }
    };
    let hidden = false;
    const close = () => {
      hidden = true;
      release();
      setLocked(false);
    };
    const focus = () => {
      if (!hidden) return;
      hidden = false;
      mounted.current = true;
    };
    window.addEventListener("vw:desktop-close", close);
    window.addEventListener("focus", focus);
    return () => {
      window.removeEventListener("vw:desktop-close", close);
      window.removeEventListener("focus", focus);
      release();
    };
  }, [sessionId, core, open, composer]);
  useEffect(() => {
    if (!ready || core === null) return;
    if (heldQueueId === null) {
      seenHeld.current = null;
      return;
    }
    if (
      active.current !== null ||
      pending.current ||
      releases.get(core)?.has(sessionId) ||
      [...composer.queueEditSaves.values()].some(
        (save) => save.sessionId === sessionId && save.queueItemId === heldQueueId,
      )
    ) {
      seenHeld.current = heldQueueId;
      return;
    }
    if (seenHeld.current === heldQueueId) return;
    seenHeld.current = heldQueueId;
    void core
      .run({ type: "cancelOrphanedQueueEdit", sessionId, queueItemId: heldQueueId })
      .catch(() => {
        composer.note(sessionId, TEXT.queueEditCancelError);
      });
  }, [core, composer, editing, heldQueueId, ready, sessionId]);
  useEffect(() => {
    if (
      !ready ||
      editing === null ||
      saving ||
      queued.some((item) => item.id === editing.queueItemId)
    )
      return;
    let current = true;
    queueMicrotask(() => {
      const lock = active.current;
      const kept = latest.current.editing;
      if (
        !current ||
        lock === null ||
        kept === null ||
        inSave.current ||
        lock.queueItemId !== kept.queueItemId
      )
        return;
      active.current = null;
      setLocked(false);
      composer.restoreQueueEdit(sessionId, kept.text, kept.queueItemId, { operation: lock.editId });
      composer.note(
        sessionId,
        "This queued message is no longer waiting. Your edit is in the message box.",
      );
      if (core !== null)
        void releaseEdit(core, lock, () => {
          composer.note(sessionId, TEXT.queueEditCancelError);
        });
      requestComposerFocus(sessionId);
    });
    return () => {
      current = false;
    };
  }, [sessionId, core, composer, ready, editing, queued, saving]);
  useEffect(() => {
    if (previousRunning.current && !running && active.current !== null) {
      setEnded(true);
      say(TEXT.queueEditEndedAnnouncement, active.current.queueItemId);
    }
    previousRunning.current = running;
  }, [running, say]);
  const save = async () => {
    const lock = active.current;
    const current = latest.current.editing;
    if (lock === null || current === null || inSave.current || composer.actions === null) return;
    if (retry.current?.text !== current.text)
      retry.current = { text: current.text, key: crypto.randomUUID() };
    inSave.current = true;
    let finish: (ok: boolean) => void = () => undefined;
    const done = new Promise<boolean>((resolve) => {
      finish = resolve;
    });
    inflight.current = { done };
    setSaving(true);
    setError(false);
    const ok = await composer.actions.replaceQueued(
      sessionId,
      lock.queueItemId,
      current.text,
      lock.editId,
      retry.current.key,
    );
    inSave.current = false;
    if (ok) {
      active.current = null;
      if (mounted.current) setLocked(false);
      retry.current = null;
      if (mounted.current) {
        say(TEXT.queueEditSavedAnnouncement, lock.queueItemId);
        returnFocus(lock.queueItemId);
      }
    } else if (!mounted.current) {
      active.current = null;
      const released =
        core !== null &&
        (await releaseEdit(core, lock, () => {
          composer.note(sessionId, TEXT.queueEditCancelError);
        }));
      finish(released);
    } else if (composer.store.get().editingBySession[sessionId] === undefined) {
      active.current = null;
      setLocked(false);
      returnFocus(lock.queueItemId);
    } else setError(true);
    if (ok || mounted.current) finish(true);
    inflight.current = null;
    if (mounted.current) setSaving(false);
  };
  const cancel = async () => {
    const lock = active.current;
    if (lock === null || inSave.current) return;
    inSave.current = true;
    let finish: (ok: boolean) => void = () => undefined;
    const done = new Promise<boolean>((resolve) => {
      finish = resolve;
    });
    inflight.current = { done };
    setSaving(true);
    try {
      await call("cancel", lock);
      active.current = null;
      if (mounted.current) setLocked(false);
      composer.clearEditing(sessionId);
      retry.current = null;
      finish(true);
      if (mounted.current) {
        say(TEXT.queueEditCancelledAnnouncement, lock.queueItemId);
        returnFocus(lock.queueItemId);
      }
    } catch (thrown) {
      composer.note(sessionId, toCallError(thrown).error.message);
      // Notifications may have been queued before the start. Only a read made after
      // the failed cleanup can establish that this editor was released.
      try {
        const read = await core?.run({
          type: "call",
          method: "session/turn/queue/read",
          params: { sessionId },
        });
        const result = read?.type === "reply" ? read.result : null;
        const queue =
          typeof result === "object" && result !== null && !Array.isArray(result)
            ? result["queue"]
            : null;
        if (
          mounted.current &&
          active.current === lock &&
          typeof queue === "object" &&
          queue !== null &&
          !Array.isArray(queue) &&
          queue["paused"] === true &&
          queue["editing"] === null &&
          Array.isArray(queue["items"]) &&
          queue["items"].some(
            (item) =>
              typeof item === "object" &&
              item !== null &&
              !Array.isArray(item) &&
              item["id"] === lock.queueItemId,
          )
        ) {
          active.current = null;
          setLocked(false);
          retry.current = null;
          const kept = latest.current.editing;
          if (kept !== null && kept.queueItemId === lock.queueItemId)
            composer.restoreQueueEdit(sessionId, kept.text, kept.queueItemId, {
              operation: lock.editId,
            });
          returnFocus(lock.queueItemId);
        }
      } catch {
        // Ambiguous release: keep the editor and its lock, never orphan it.
      }
      finish(false);
    } finally {
      inSave.current = false;
      if (mounted.current) finish(true);
      inflight.current = null;
      if (mounted.current) setSaving(false);
    }
  };
  return {
    opening,
    saving,
    error,
    ended,
    visible: locked ? editing : null,
    open: (item: QueuedTurn) => void open(item, item.text, false),
    save: () => void save(),
    cancel: () => void cancel(),
  };
}
