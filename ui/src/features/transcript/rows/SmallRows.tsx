/**
 * The small rows of the transcript: notice pills (Vibe's `notice` entries: plan review, agent
 * changed, scheduled loop, errors), checkpoint dividers ("Context compacted", "Session resumed",...),
 * the end-of-turn row and the generic row for entry types newer than this build.
 * The end-of-turn row shows "turn complete · 3.2s" with the stop reason, failed (Vibe's error text), and interrupted (a turn cut off
 * by a crash or a stop).
 * Error texts from the model provider go through `useErrorText`: a plain line, or the
 * provider's status code and message, as the Settings switch says.
 * Adapted from ShellX.
 * Depends on: model/entries, Time, state/errorDetail. Called by: RowView.
 */
import { Badge, Button } from "../../../components/Controls";
import { type ReactElement, memo } from "react";

import { useErrorText } from "../../../state/errorDetail";
import { TEXT } from "../../../vocabulary";
import { useOptionalApp } from "../../shell/AppContext";
import { type Obj, detailOf, entryId, entryType, num, obj, str } from "../model/entries";
import { noticeText } from "../model/notices";
import { formatElapsed } from "./Time";

/** A notice pill; `level` (`info`, `warning`, `error`) sets its tone. */
export const NoticeRow = memo(function NoticeRow({
  entry,
  sessionId,
}: {
  entry: Obj;
  sessionId?: string;
}): ReactElement {
  const core = useOptionalApp()?.core;
  const id = entryId(entry);
  const kind = str(detailOf(entry)["kind"]) ?? "";
  const level = str(entry["level"]) ?? "info";
  const message = useErrorText(
    noticeText(entry),
    sessionId === undefined ? undefined : { sessionId, rowId: entryId(entry), persistent: true },
  );
  return (
    <Badge presentation="notice" state={level} as="div" data-entry-id={id} data-kind={kind}>
      <span
        className={`px ${level === "error" ? "err" : level === "warning" ? "warn" : "ok"}`}
        aria-hidden="true"
      />
      {level === "error" ? <span className="sr">Error: </span> : null}
      {message}
      {kind === "subagent_stop_unconfirmed" &&
      id !== "" &&
      sessionId !== undefined &&
      core != null ? (
        <Button
          appearance="compact"
          data-testid="transcript.dismiss-subagent-stop"
          onClick={() => {
            void core
              .run({ type: "dismissSubagentStopNotice", sessionId, noticeId: id })
              .catch(() => undefined);
          }}
        >
          Dismiss
        </Button>
      ) : null}
    </Badge>
  );
});

const CHECKPOINT_TEXT: Record<string, string> = {
  compaction: "Context compacted",
  resume: "Chat resumed",
  clear: `${TEXT.newChat} started`,
  rewind: "Chat rewound",
  agent_change: `${TEXT.accessMode} changed`,
};

/** A checkpoint divider. */
export const DividerRow = memo(function DividerRow({
  entry,
  text: display,
}: {
  entry: Obj;
  text?: string;
}): ReactElement {
  const kind = str(entry["kind"]) ?? "";
  const text =
    display ??
    (kind === "model_change"
      ? "Model changed"
      : kind === "agent_change"
        ? noticeText(entry)
        : str(entry["message"]) || CHECKPOINT_TEXT[kind] || "Checkpoint");
  return (
    <div
      className="tx-divider"
      role="separator"
      aria-label={text}
      data-entry-id={entryId(entry)}
      data-kind={kind}
    >
      <span>{text}</span>
    </div>
  );
});

/** The end of a turn: complete (with its duration), failed, declined (ended at the person's No) or interrupted. */
export const TurnEndRow = memo(function TurnEndRow({
  turn,
  declined = false,
  sessionId,
}: {
  turn: Obj;
  declined?: boolean;
  sessionId?: string;
}): ReactElement {
  const status = str(turn["status"]) ?? "";
  const error = useErrorText(
    str(obj(turn["error"])?.["message"]) ?? "The turn failed.",
    sessionId === undefined
      ? undefined
      : { sessionId, rowId: str(turn["id"]) ?? "", persistent: true },
  );
  const started = num(turn["startedAt"]);
  const completed = num(turn["completedAt"]);
  const took =
    started !== null && completed !== null && completed > started
      ? formatElapsed(completed - started)
      : null;
  if (status === "failed") {
    return (
      <div className="turn-end fail" data-turn-id={str(turn["id"]) ?? ""}>
        <span className="px err" aria-hidden="true" />
        Turn failed: {error}
      </div>
    );
  }
  if (status === "interrupted") {
    return (
      <div className="turn-end int" data-turn-id={str(turn["id"]) ?? ""}>
        <span className="px warn" aria-hidden="true" />
        {declined ? "Declined" : "Interrupted"}
        {took === null ? "" : ` after ${took}`}:{" "}
        {declined ? "the turn ended." : "the turn did not finish."}
      </div>
    );
  }
  const loopBlocked = turn["vwLoopToolsBlocked"] === true;
  const label = loopBlocked
    ? TEXT.loopRunToolsBlocked
    : turn["stopReason"] === "limit"
      ? "Stopped at the turn limit"
      : "Turn complete";
  return (
    <div className={`turn-end ${loopBlocked ? "int" : "ok"}`} data-turn-id={str(turn["id"]) ?? ""}>
      <span className={`px ${loopBlocked ? "warn" : "ok"}`} aria-hidden="true" />
      {label}
      {took === null ? "" : ` · ${took}`}
    </div>
  );
});

/** An entry of a type this build does not know: shown as text, never dropped, never a crash. */
export const OtherRow = memo(function OtherRow({ entry }: { entry: Obj }): ReactElement {
  const text = str(entry["message"]) ?? str(entry["text"]) ?? str(entry["title"]) ?? "";
  return (
    <div className="other-row" data-entry-id={entryId(entry)}>
      <span className="other-type">{entryType(entry) || "entry"}</span> {text}
    </div>
  );
});
