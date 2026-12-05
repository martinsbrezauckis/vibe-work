/**
 * The expanded body of one effect step, per `detail.kind` (`web_search`: query,
 * sources, the search answer): `shell` shows the command and
 * the tail of its output; `file_edit` / `file_write` an inline diff; `file_read` the head of what was
 * read; `todo` the list; `subagent` the agent and task; anything else (including kinds newer than
 * this build) the input and output as text. File steps name their file as a File tab reference, and paths in
 * tool output are clickable once the core permits it. Typed MCP auth failures offer sign-in. Never refusals for
 * app tools use their plain name. Other failures keep Vibe's text, along with warnings and approval notes.
 * Depends on: model (entries, diff, todos), DiffView, ShowAll, connector actions. Called by: StepItem.
 * Invariants: everything untrusted is plain text in `<pre>`/text nodes (no Markdown here: tool output
 * is not the model's prose); long output is cut (`ShowAll`).
 */
import type { ReactElement } from "react";

import type { JsonValue } from "../../../protocol/core";
import { LinkButton } from "../../../components/Controls";
import { useConnectorActions } from "../../connectors/hooks";
import { OWN_TOOLS, term } from "../../../vocabulary";
import { editDiff, writeDiff } from "../model/diff";
import {
  type EffectView,
  type Obj,
  arr,
  entryId,
  inputOf,
  mcpSignInRequired,
  obj,
  num,
  outputOf,
  outputText,
  str,
} from "../model/entries";
import { isWebSearch } from "../model/sources";
import { DiffView } from "./DiffView";
import { SearchBody } from "./SearchBody";
import { FileRef } from "../../files/FileRef";
import { ShowAll } from "./ShowAll";
import { StepDiffActions } from "./StepDiffActions";

function json(value: JsonValue | undefined): string {
  if (value === undefined || value === null) return "";
  return typeof value === "string" ? value : JSON.stringify(value, null, 2);
}

/** Text output of a shell run: Vibe's `outputText`, else the structured output's streams. */
function shellOutput(entry: Obj): string {
  const text = outputText(entry);
  if (text !== "") return text;
  const out = outputOf(entry);
  return (
    str(out?.["output"]) ?? [str(out?.["stdout"]), str(out?.["stderr"])].filter(Boolean).join("")
  );
}

function KindBody({ entry, view }: { entry: Obj; view: EffectView }): ReactElement | null {
  const id = entryId(entry);
  const input = inputOf(entry);
  const output = outputOf(entry);
  // Web searches (built-in tool or the hosted connector): query + sources instead of raw JSON.
  if (isWebSearch(entry)) return <SearchBody entry={entry} view={view} />;
  switch (view.kind) {
    case "shell": {
      const out = shellOutput(entry);
      return (
        <>
          <pre className="cmd">$ {str(input?.["command"]) ?? view.target}</pre>
          {out !== "" ? <ShowAll id={`${id}:out`} text={out} tail linkify /> : null}
        </>
      );
    }
    case "file_search": {
      return (
        <>
          <p>Search: {str(input?.["pattern"]) ?? ""}</p>
          <ul className="source-list">
            {arr(output?.["parsedMatches"]).map((raw, i) => {
              const match = obj(raw);
              const file = str(match?.["file"]) ?? str(match?.["path"]);
              return file === null ? null : (
                <li key={i}>
                  <FileRef path={file} line={num(match?.["line"]) ?? num(match?.["lineNumber"])}>
                    {file}
                  </FileRef>
                </li>
              );
            })}
          </ul>
          <ShowAll id={`${id}:matches`} text={str(output?.["matches"]) ?? ""} linkify />
        </>
      );
    }
    case "file_edit":
    case "file_write": {
      const diff = view.kind === "file_edit" ? editDiff(entry) : writeDiff(entry);
      return diff === null ? null : (
        <DiffView
          diff={diff}
          id={id}
          headerActions={
            view.status === "completed" && diff.path !== "" ? (
              <StepDiffActions diff={diff} sessionId={str(entry["sessionId"])} />
            ) : null
          }
        />
      );
    }
    case "file_read": {
      const content = str(output?.["content"]);
      return content === null ? null : <ShowAll id={`${id}:read`} text={content} />;
    }
    case "todo": {
      const todos = arr(output?.["todos"] ?? input?.["todos"]);
      return (
        <ul className="todo-list">
          {todos.map((raw, i) => {
            const todo = obj(raw);
            const status = str(todo?.["status"]) ?? "pending";
            return (
              <li key={i} data-status={status}>
                <span className="todo-mark" aria-hidden="true" />
                <span className="sr">{status}: </span>
                {str(todo?.["content"]) ?? ""}
              </li>
            );
          })}
        </ul>
      );
    }
    case "subagent": {
      const detail = obj(entry["detail"]);
      return (
        <dl className="kv">
          <dt>Agent</dt>
          <dd>
            {
              term(
                "accessModes",
                str(detail?.["agentName"]) ??
                  str(input?.["name"]) ??
                  str(input?.["agent"]) ??
                  "subagent",
              ).name
            }
          </dd>
          <dt>Task</dt>
          <dd>{str(input?.["message"]) ?? str(input?.["task"]) ?? ""}</dd>
        </dl>
      );
    }
    default: {
      const inText = json(input ?? undefined);
      const outText = outputText(entry) || json(output ?? undefined);
      return (
        <>
          {inText !== "" ? <ShowAll id={`${id}:in`} text={inText} className="out in" /> : null}
          {outText !== "" ? <ShowAll id={`${id}:out`} text={outText} linkify /> : null}
        </>
      );
    }
  }
}

/** The file a `file_read` / `file_write` / `file_edit` step touched, as Vibe wrote its path. */
function filePathOf(entry: Obj, view: EffectView): string | null {
  if (view.kind !== "file_read" && view.kind !== "file_write" && view.kind !== "file_edit")
    return null;
  return (
    str(inputOf(entry)?.["filePath"]) ??
    str(outputOf(entry)?.["filePath"]) ??
    str(outputOf(entry)?.["file"])
  );
}

/** Expanded input, output and notices for a tool effect. */
function EffectDetails({ entry, view }: { entry: Obj; view: EffectView }): ReactElement {
  const file = filePathOf(entry, view);
  const connectors = useConnectorActions();
  const needsSignIn = mcpSignInRequired(entry);
  return (
    <div className="step-b">
      {file !== null && file !== "" ? (
        <p className="step-file">
          File:{" "}
          <FileRef path={file} line={null}>
            {file}
          </FileRef>
        </p>
      ) : null}
      {view.error !== null ? (
        <p
          className={needsSignIn ? "server-note" : "key-problem"}
          role={needsSignIn ? "status" : "alert"}
        >
          {view.error}
        </p>
      ) : null}
      {needsSignIn ? (
        <LinkButton
          data-testid="transcript.step-body-sign-in"
          type="button"
          disabled={connectors === null}
          onClick={() => void connectors?.open()}
        >
          Open Tools
        </LinkButton>
      ) : (
        <KindBody entry={entry} view={view} />
      )}
      {view.warnings.length > 0 ? (
        <ul className="server-note" role="status">
          {view.warnings.map((w, i) => (
            <li key={i}>{w}</li>
          ))}
        </ul>
      ) : null}
      {view.approvalNote !== null && view.approvalNote !== "" ? (
        <p className="step-note">{view.approvalNote}</p>
      ) : null}
    </div>
  );
}

const ownToolNames: Readonly<Record<string, string>> = OWN_TOOLS;

/** A confirmed app-tool Never refusal, whether the live entry or the projected read supplied it. */
function ownToolNeverReason(entry: Obj): string | null {
  const tool = str(obj(entry["detail"])?.["toolName"]);
  const prefix = "mcp_vw.";
  if (tool === null || !tool.startsWith(prefix)) return null;
  const name = tool.slice(prefix.length);
  const plain = Object.hasOwn(ownToolNames, name) ? ownToolNames[name] : undefined;
  const state = obj(entry["state"]);
  const error = obj(state?.["error"]);
  if (
    plain === undefined ||
    state?.["status"] !== "failed" ||
    state["approvalSource"] !== "never" ||
    state["approvalType"] !== "never" ||
    state["decision"] !== "skip" ||
    error?.["code"] !== "tool_denied"
  )
    return null;
  const reason = `Not run: your rule for "${plain}" says Never.`;
  const message = error["message"];
  return message === reason || message === `Tool 'vw_${name}' is permanently disabled`
    ? reason
    : null;
}

/** The body of one effect step. */
export function StepBody({
  entry,
  view,
  refusal = null,
}: {
  entry: Obj;
  view: EffectView;
  refusal?: string | null;
}): ReactElement {
  const reason = refusal ?? ownToolNeverReason(entry);
  if (reason === null) return <EffectDetails entry={entry} view={view} />;
  return (
    <div className="step-b">
      <p className="key-problem" role="alert">
        {reason}
      </p>
    </div>
  );
}
