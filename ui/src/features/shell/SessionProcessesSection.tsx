/**
 * The open session's part of the Processes dialog: its dev servers and long commands, each with
 * its command, kind, ports, Output (live while shown; a Terminal tab server's output is in that tab) and Stop.
 * Depends on: AppContext, state/createStore, state/sessionProcesses. Called by: LeftRunning (the Processes dialog).
 * Invariants: renders only; output is text in a `<pre>` (never HTML). Stopping an earlier chat's process
 * asks for confirmation in Core; other Stop clicks remain the window's decision.
 */
import { TEXT } from "../../vocabulary";
import type { ReactElement } from "react";

import { Button } from "../../components/Controls";
import type { SessionProcessView } from "../../protocol/core";
import { useStore } from "../../state/createStore";
import { type SessionProcesses, processTitle } from "../../state/sessionProcesses";

const KIND_TEXT: Record<string, string> = {
  vibe: "Vibe's background process: it ends when Vibe or this chat's connection ends.",
  vibeEarlier: "Vibe's background process from an earlier chat. Stopping it requires confirmation.",
  started:
    "Started for the agent by Vibe Work: it keeps running until you stop it, also after you quit.",
  // Quitting ends the Terminal tab and what runs in it, but a program detached from the terminal
  // keeps running, by the person's own choice, and the next start does not list it; say so where it is listed now.
  terminal:
    "Started in this chat's Terminal tab: it stops when you quit, unless it was detached from the terminal (nohup, setsid, disown). A detached program keeps running after you quit and is not listed here again.",
};

/** The short kind words of a row. */
const KIND_WORDS: Record<string, string> = {
  started: "started for the agent",
  terminal: "started in the Terminal tab",
  vibe: "Vibe background process",
  vibeEarlier: "Vibe background process",
};

function Row({
  item,
  procs,
  output,
  stopping,
}: {
  item: SessionProcessView;
  procs: SessionProcesses;
  output: string | null | undefined;
  stopping: boolean;
}): ReactElement {
  const title = processTitle(item);
  const running = item.status === "running";
  const unconfirmed = item.status === "unconfirmed";
  return (
    <li data-item-id={item.id} data-session-process={item.id} data-kind={item.kind}>
      <div className="proc-row">
        <span className="left-running-what">
          <span className="mono proc-cmd" title={title}>
            {title}
          </span>
          <span className="d" title={KIND_TEXT[item.kind] ?? ""}>
            {KIND_WORDS[item.kind] ?? KIND_WORDS["vibe"]}
            {` · ${unconfirmed ? TEXT.processNotConfirmed : item.status}`}
            {item.ports.length > 0 &&
              ` · port${item.ports.length === 1 ? "" : "s"} ${item.ports.join(", ")}`}
            {item.pid !== null && ` · pid ${String(item.pid)}`}
            {item.kind === "vibeEarlier" && " · from the earlier chat"}
            {item.earlier && " · from last time"}
          </span>
          {unconfirmed && <span className="d">{TEXT.processNotConfirmedReason}</span>}
        </span>
        {item.kind !== "terminal" && (
          <Button
            data-testid="shell.session-processes-section-toggle-output"
            aria-expanded={output !== undefined}
            aria-label={`${output === undefined ? "Show" : "Hide"} the output of ${title}`}
            onClick={() => {
              procs.toggleOutput(item.id);
            }}
          >
            Output
          </Button>
        )}
        <Button
          data-testid="shell.session-processes-section-stop"
          variant="danger"
          shape="outlined"
          disabled={stopping || !running}
          title={unconfirmed ? TEXT.processNotConfirmedReason : undefined}
          aria-label={stopping ? undefined : `Stop ${title}`}
          onClick={() => {
            void procs.stop(item.id);
          }}
        >
          {stopping ? TEXT.chatStopping : "Stop"}
        </Button>
      </div>
      {output !== undefined && (
        <pre className="proc-output" aria-label={`Output of ${title}`} aria-live="off">
          {output ?? "Reading…"}
        </pre>
      )}
    </li>
  );
}

/** The section (a heading, the rows, or a line saying there is nothing). */
export function SessionProcessesSection({ procs }: { procs: SessionProcesses }): ReactElement {
  const state = useStore(procs.store, (s) => s);
  return (
    <section className="proc-section" data-testid="session-processes">
      <h3>{TEXT.thisSession}</h3>
      {state.sessionId === null ? (
        <p className="d">Open a chat to see its processes.</p>
      ) : state.items.length === 0 ? (
        <p className="d" data-testid="session-processes-empty">
          No dev servers or long commands are running for this chat.
        </p>
      ) : (
        <ul className="left-running-list">
          {state.items.map((item) => (
            <Row
              key={item.id}
              item={item}
              procs={procs}
              output={item.id in state.outputs ? (state.outputs[item.id] ?? null) : undefined}
              stopping={state.stopping.includes(item.id)}
            />
          ))}
        </ul>
      )}
    </section>
  );
}
