/**
 * The transcript of one session: the session's history as rows (`model/build.ts`) in a
 * virtualised list (`virtua` 0.53.3 `VList`), the pinned todo strip, "Jump to latest" and Quote in reply for a selection in an answer (`useQuoteMenu`). Prompts are announced by the
 * app's announcer (`features/ask/askAnnouncements.ts`), not here; a card that "Go to the waiting prompt" asks
 * for is scrolled into view.
 * Depends on: model (memo, todos), rows/RowView, useFollow, TodoStrip, the ask card focus requests,
 * the core and transcript stores. Called by: the shell's content area (keyed by session id, so switching sessions
 * starts fresh).
 * Invariants: the component reads the store only; a session the app knows only from the listing is
 * loaded once (`ensureLoaded`); rows are rebuilt on every store change but unchanged rows keep their
 * identity, so `RowView` (memo) skips them.
 */
import { term, TEXT } from "../../vocabulary";
import { type ReactElement, useEffect, useMemo, useRef } from "react";
import { useStore } from "../../state/createStore";
import { useCoveredByPage } from "../shell/coverContext";
import { Icon } from "../../components/Icon";
import { VList, type VListHandle } from "virtua";

import type { JsonValue } from "../../protocol/core";
import { DiagramOpenerProvider } from "../diagram/OpenerProvider";
import { FileRefsProvider } from "../files/FileRef";
import { useApp } from "../shell/AppContext";
import { useCoreState } from "../shell/hooks";
import { useTranscriptUi } from "./hooks";
import { useStepTarget } from "./useStepTarget";
import { FindBar } from "./FindBar";
import { SourcesPanel } from "./SourcesPanel";
import type { Row } from "./model/build";
import { withLiveApprovals } from "./model/callbacks";
import { createTranscriptBuilder } from "./model/memo";
import { subagentRows } from "./model/subagentRows";
import { latestTodos } from "./model/todos";
import { RowView } from "./rows/RowView";
import { TodoStrip } from "./TodoStrip";
import { PausedLine } from "./PausedLine";
import { LocalNetworkAsk } from "../ask/LocalNetworkAsk";
import { onCardFocusRequest, pendingCardFocus } from "../ask/cardFocus";
import { protectedChangeOf } from "./model/protectedChange";
import { str } from "./model/entries";
import { useFollow } from "./useFollow";
import { useHistoryAnchor } from "./useHistoryAnchor";
import { useQuoteMenu } from "./useQuoteMenu";

const NONE: readonly JsonValue[] = [];

function list(value: JsonValue | undefined): readonly JsonValue[] {
  return Array.isArray(value) ? value : NONE;
}

/** True for a row that waits for the user's answer (a card, or an open Chrome Control card). */
function waiting(row: Row): boolean {
  if (row.kind === "callback") return true;
  if (row.kind === "protectedChange") return protectedChangeOf(row.entry)?.status === "pending";
  return false;
}

/** The AskCard id a row holds (`AskCard`'s `id`), if it is a card. */
function cardIdOfRow(row: Row): string | null {
  if (row.kind === "protectedChange") return row.key;
  if (row.kind === "callback") return str(row.entry["callbackId"]);
  return null;
}

/** Renders the transcript of `sessionId`. */
export function Transcript({ sessionId }: { sessionId: string }): ReactElement {
  const covered = useCoveredByPage();
  const app = useApp();
  const { transcript, find } = app;
  // Quote in reply: a right click on text selected in one of Vibe's answers.
  const quote = useQuoteMenu(app, sessionId);
  const finding = useStore(find.store, (s) => s.conversation?.sessionId === sessionId);
  const entry = useCoreState((s) => s.sessions[sessionId]);
  const loading = useTranscriptUi((s) => s.loading[sessionId] === true);
  const builder = useMemo(() => createTranscriptBuilder(), []);
  const history = list(entry?.state?.["history"]);
  const activeCallbacks = entry?.state?.["activeCallbacks"];
  const asks = useCoreState((s) => s.asks);
  const displayHistory = useMemo(
    () => withLiveApprovals(history, activeCallbacks, asks, sessionId),
    [history, activeCallbacks, asks, sessionId],
  );
  const built = builder.build(displayHistory, list(entry?.state?.["turns"]), entry?.session);
  // a subagent's open card (its child session is not loaded) is shown at the end of the parent's
  // transcript, under "Waiting for a subagent", and answered for the child.
  const cards = useCoreState((s) => s.subagentCards);
  const childSessions = entry?.state?.["childSessions"];
  const childRows = useMemo(
    () => subagentRows(cards, sessionId, childSessions),
    [cards, sessionId, childSessions],
  );
  const rows = useMemo(
    () => (childRows.length === 0 ? built : [...built, ...childRows]),
    [built, childRows],
  );
  const todos = useMemo(() => latestTodos(history), [history]);
  const listRef = useRef<VListHandle>(null);
  const attention = rows.reduce((last, row, index) => (waiting(row) ? index : last), -1);
  const follow = useFollow(listRef, rows.length, rows, { paused: finding || covered, attention });
  const rememberAnchor = useHistoryAnchor(listRef, rows, follow.pinned || attention >= 0);
  useStepTarget(sessionId, rows, listRef, follow.pause);
  // "Go to the waiting prompt": a card the list has not drawn is scrolled into view (it then takes the focus).
  useEffect(() => {
    const scroll = (id: string) => {
      const index = rows.findIndex((row) => cardIdOfRow(row) === id);
      if (index >= 0) listRef.current?.scrollToIndex(index, { align: "end" });
    };
    const waiting = pendingCardFocus();
    if (waiting !== null) scroll(waiting);
    return onCardFocusRequest(scroll);
  }, [rows]);
  const unloaded = entry !== undefined && entry.state === null && !entry.localOnly;

  useEffect(() => {
    if (unloaded) void transcript.ensureLoaded(sessionId);
  }, [transcript, sessionId, unloaded]);

  if (entry === undefined || unloaded || loading) {
    return (
      <div className="tx tx-empty" role="status">
        {entry === undefined ? `${TEXT.thisSession} is not loaded.` : "Loading the chat…"}
      </div>
    );
  }
  return (
    <FileRefsProvider sessionId={sessionId}>
      <DiagramOpenerProvider sessionId={sessionId}>
        <div
          data-testid="transcript.view"
          className="tx"
          {...follow.intent}
          onContextMenu={quote.onContextMenu}
          onKeyDown={(event) => {
            follow.intent.onKeyDown(event);
            quote.onKeyDown(event);
          }}
        >
          {quote.element}
          {/* find in this conversation (Ctrl F, or a message result of the global search). */}
          <FindBar sessionId={sessionId} rows={rows} listRef={listRef} />
          {todos !== null && todos.length > 0 ? <TodoStrip todos={todos} /> : null}
          <PausedLine sessionId={sessionId} />
          <LocalNetworkAsk sessionId={sessionId} />
          {rows.length === 0 ? (
            <div className="tx-empty">
              <p>No messages yet. Vibe&apos;s answers, steps and approvals appear here.</p>
            </div>
          ) : (
            <VList
              ref={listRef}
              data={rows}
              className="tx-list"
              aria-label={term("workNames", "session").name}
              role="list"
              aria-live="off"
              data-focus-region="transcript"
              tabIndex={0}
              onScroll={(offset) => {
                follow.onScroll(offset);
                rememberAnchor(offset);
              }}
              onResize={follow.onResize}
            >
              {(row: Row, index: number) => (
                <div role="listitem" aria-posinset={index + 1} aria-setsize={rows.length}>
                  {index === 0 && entry.state?.["historyTruncated"] === true ? (
                    <div className="tx-row">
                      <div className="other-row">Older messages are not shown.</div>
                    </div>
                  ) : null}
                  <RowView key={row.key} row={row} sessionId={sessionId} />
                </div>
              )}
            </VList>
          )}
          {follow.pinned ? null : (
            <button
              data-testid="transcript.transcript-jump-latest"
              type="button"
              className="jump-latest"
              title="Jump to latest message"
              aria-label="Jump to latest message"
              onClick={follow.jump}
            >
              <Icon name="arrow-down" size={14} />
              Jump to latest
            </button>
          )}
          {/* Not while a page covers the work view: the page shows its own content. */}
          {!covered && <SourcesPanel />}
        </div>
      </DiagramOpenerProvider>
    </FileRefsProvider>
  );
}
