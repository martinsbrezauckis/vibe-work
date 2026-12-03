/**
 * The session's loops above the message box: one line while the session has any ("2 loops run by themselves", the
 * next run), and a list on request with each loop's prompt, schedule, next run and a Delete button. A loop is a
 * prompt Vibe sends as a new turn of this session on a timer, so the line is always shown while one exists: the
 * user is never surprised by turns they did not type. The list also says what the loop may do (the session's
 * access mode) and when it runs (only while Vibe Work has the session open).
 * Depends on: the composer store hooks, the composer facade (`loadLoops`, `deleteLoop`, `clearLoops`), the loops
 * model, Icon. Called by: Composer.
 * Invariants: render and event wiring only; the list is Vibe's (`loops/list`), re-read when a turn ends, after a
 * change and shortly after a loop's time has passed; nothing renders for a session without loops.
 */
import { Button } from "../../components/Controls";
import { type ReactElement, useEffect, useRef, useState } from "react";

import { Icon } from "../../components/Icon";
import { TEXT, wording } from "../../vocabulary";
import { useKeyReadiness } from "../shell/KeyNotice";
import { intervalWord, LoopEdit } from "./LoopEdit";
import { useApp } from "../shell/AppContext";
import { NONE, useComposerState, useNowSeconds } from "./hooks";
import type { AccessMode } from "./model/access";
import { everyText, loopPromptName, loopsRun, nextText, soonest } from "./model/loops";

/** How long after a loop's time a re-read waits (Vibe starts it within a second when the session is idle), seconds. */
const OVERDUE_GRACE = 2;
/** Fewest milliseconds between two re-reads of an overdue list. */
const REREAD_MS = 8_000;

/** The Loops list of `sessionId`; `mode` is the session's access mode (named in the list), `running` a turn in progress. */
export function LoopsStrip({
  sessionId,
  running,
  turnId = null,
  mode,
}: {
  sessionId: string;
  running: boolean;
  turnId?: string | null;
  mode: AccessMode | null;
}): ReactElement | null {
  const { composer } = useApp();
  const actions = composer.actions;
  const key = useKeyReadiness();
  const read = useComposerState((s) => s.loops[sessionId]);
  const open = useComposerState((s) => s.loopsOpen[sessionId] === true);
  const edit = useComposerState((s) => s.loopEdits[sessionId]);
  const runs = useComposerState((s) => s.loopRuns[sessionId]);
  const baseRows = read ?? NONE;
  const rows =
    edit !== undefined && !baseRows.some((row) => row.id === edit.row.id)
      ? [...baseRows, edit.row]
      : baseRows;
  const active = rows.length > 0;
  const now = useNowSeconds(active);
  const [deleting, setDeleting] = useState<ReadonlySet<string>>(new Set());
  const stripRef = useRef<HTMLElement>(null);
  const readAt = useRef(-Infinity);
  const wasRunning = useRef(running);

  // Re-read on opening: the agent may have changed loops while another chat was shown.
  useEffect(() => {
    void actions?.loadLoops(sessionId, true);
  }, [actions, sessionId]);
  // A finished turn may have added or cancelled loops (the model can schedule through its `cron` tool) and has
  // moved the next time of a loop that fired.
  useEffect(() => {
    if (wasRunning.current && !running) {
      readAt.current = performance.now();
      void actions?.loadLoops(sessionId, true);
    }
    wasRunning.current = running;
  }, [actions, sessionId, running]);
  // A loop whose time has passed has fired (or waits for an idle session): read the list again, not more than once
  // every few seconds, so its next time and a fired loop's new state show without a turn ending. The tick (`now`)
  // only re-runs this; the test uses the clock itself, so a render that still holds an old tick cannot trigger a read.
  const first = soonest(baseRows);
  useEffect(() => {
    if (first === null || running) return;
    const clock = performance.now();
    if (Date.now() / 1000 < first.nextFireAt + OVERDUE_GRACE || clock - readAt.current < REREAD_MS)
      return;
    readAt.current = clock;
    void actions?.loadLoops(sessionId, true);
  }, [actions, sessionId, running, now, first]);

  useEffect(() => {
    for (const [id, run] of Object.entries(runs ?? {})) {
      const current = baseRows.find((row) => row.id === id);
      if (
        run.status === "starting" &&
        (running ||
          (read !== undefined && (current === undefined || current.nextFireAt !== run.nextFireAt)))
      ) {
        composer.setLoopRun(sessionId, id, null);
      } else if (
        run.status === "waiting" &&
        (!running ||
          (run.turnId !== null && turnId !== null && run.turnId !== turnId) ||
          (read !== undefined && (current === undefined || current.nextFireAt !== run.nextFireAt)))
      )
        composer.setLoopRun(sessionId, id, null);
    }
  }, [baseRows, composer, read, running, runs, sessionId, turnId]);

  if (!active) return null;
  const listId = `loops-list-${sessionId}`;
  const remove = (id: string): void => {
    setDeleting((was) => new Set(was).add(id));
    void Promise.resolve(actions?.deleteLoop(sessionId, id)).finally(() => {
      setDeleting((was) => {
        const left = new Set(was);
        left.delete(id);
        return left;
      });
    });
  };
  const toggle = open ? "Hide the loops" : "Show the loops";
  return (
    <section
      ref={stripRef}
      className="loops"
      aria-label="Loops"
      data-testid="composer.loops-strip"
      data-open={open}
      data-session-id={sessionId}
    >
      <div className="loops-bar">
        <Icon name="refresh-cw" size={14} />
        <span className="loops-sum" role="status">
          {first === null
            ? TEXT.loopNone
            : `${loopsRun(baseRows.length)} · next ${nextText(first, now)}`}
        </span>
        <Button
          data-testid="composer.loops-strip-toggle"
          type="button"
          appearance="compact"
          aria-expanded={open}
          aria-controls={listId}
          title={toggle}
          aria-label={toggle}
          onClick={() => {
            composer.setLoopsOpen(sessionId, !open);
          }}
        >
          {open ? "Hide" : "Show"}
        </Button>
      </div>
      {open ? (
        <div id={listId} className="loops-body">
          <ul className="loops-list" aria-label="Loops of this chat">
            {rows.map((row, index) => {
              const run = runs?.[row.id];
              const reasonId = `loop-cron-${sessionId}-${row.id}`;
              const close = (id: string): void => {
                composer.setLoopEdit(sessionId, null);
                requestAnimationFrame(() => {
                  const controls = stripRef.current?.querySelectorAll<HTMLButtonElement>(
                    '[data-testid="composer.loops-strip-edit"]',
                  );
                  const target = Array.from(controls ?? []).find(
                    (node) => node.dataset.itemId === id,
                  );
                  (
                    target ??
                    stripRef.current?.querySelector<HTMLButtonElement>(
                      '[data-testid="composer.loops-strip-toggle"]',
                    )
                  )?.focus();
                });
              };
              if (edit?.row.id === row.id)
                return (
                  <li key={row.id} className="loops-item loops-item-edit" data-loop-id={row.id}>
                    <LoopEdit sessionId={sessionId} close={close} />
                  </li>
                );
              const short = loopPromptName(row.prompt, 40);
              return (
                <li key={row.id} className="loops-item" data-loop-id={row.id}>
                  <span className="loops-prompt" title={row.prompt}>
                    {row.prompt === "" ? "(no text)" : row.prompt}
                  </span>
                  <span className="loops-when">
                    {everyText(row)} ·{" "}
                    {run?.status === "waiting"
                      ? TEXT.loopRunsWhenIdle
                      : `next ${nextText(row, now)}`}
                  </span>
                  <div className="loops-actions">
                    <Button
                      data-testid="composer.loops-strip-run"
                      data-item-id={row.id}
                      appearance="compact"
                      disabled={run !== undefined || key !== null}
                      title={key?.message ?? wording(TEXT.loopRunTitle, { prompt: short })}
                      aria-label={wording(TEXT.loopRunName, { prompt: short })}
                      onClick={() => void actions?.runLoop(sessionId, row, running, turnId)}
                    >
                      {run?.status === "calling" || run?.status === "starting"
                        ? TEXT.loopStarting
                        : run?.status === "waiting"
                          ? TEXT.loopWaiting
                          : TEXT.loopRunNow}
                    </Button>
                    <Button
                      data-testid="composer.loops-strip-edit"
                      data-item-id={row.id}
                      appearance="compact"
                      disabled={row.everySeconds === null || edit !== undefined}
                      aria-describedby={row.everySeconds === null ? reasonId : undefined}
                      title={wording(TEXT.loopEditTitle, { prompt: short })}
                      aria-label={wording(TEXT.loopEditName, { prompt: short })}
                      onClick={() => {
                        if (row.everySeconds !== null)
                          composer.setLoopEdit(sessionId, {
                            row,
                            prompt: row.prompt,
                            interval: intervalWord(row.everySeconds),
                          });
                      }}
                    >
                      Edit
                    </Button>
                    <Button
                      data-testid="composer.loops-strip-delete"
                      data-item-id={row.id}
                      shape="outlined"
                      variant="danger"
                      disabled={deleting.has(row.id)}
                      title={`Delete this loop: ${short}`}
                      aria-label={wording(
                        rows.length === 1 ? TEXT.loopDeleteName : TEXT.loopDeleteNameOf,
                        { n: String(index + 1), total: String(rows.length), prompt: short },
                      )}
                      onClick={() => {
                        remove(row.id);
                      }}
                    >
                      Delete
                    </Button>
                  </div>
                  {row.everySeconds === null ? (
                    <p className="loops-cron-reason" id={reasonId}>
                      {TEXT.loopCronReason}
                    </p>
                  ) : null}
                </li>
              );
            })}
          </ul>
          <p className="loops-help">
            Each loop sends its prompt as a new turn of this chat when it is due and the chat is
            idle.
            {mode === null
              ? " It uses the chat's access mode."
              : mode.id === "auto-approve"
                ? ` ${mode.label} is on: those turns run without asking you.`
                : ` It uses the chat's access mode (${mode.label}), like a message you type.`}{" "}
            Loops run while Vibe Work has this chat open, including when you view another chat.{" "}
            {TEXT.loopRunHelp}
          </p>
          {rows.length > 1 ? (
            <Button
              data-testid="composer.loops-strip-delete-all"
              type="button"
              shape="outlined"
              variant="danger"
              title="Delete every loop of this chat"
              aria-label="Delete every loop of this chat"
              onClick={() => void actions?.clearLoops(sessionId)}
            >
              Delete all
            </Button>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}
