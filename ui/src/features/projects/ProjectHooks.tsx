/** Read-only hook inventory inside the lazy Project settings page. The core sends display text only. */
import { useEffect, useId, useState } from "react";
import type { ProjectHookRow, ProjectsResult } from "../../protocol/core/projects";
import type { HookEventType } from "../../protocol/generated/hooks";
import { useApp } from "../shell/AppContext";

const EVENT_LABELS: Record<HookEventType, string> = {
  session_start: "When a chat starts",
  session_end: "When a chat ends",
  pre_agent: "Before a message is handled",
  post_agent: "After a message is handled",
  pre_llm: "Before a model request",
  post_llm: "After a model request",
  pre_tool: "Before a tool runs",
  post_tool: "After a tool runs",
  notification: "When a notification arrives",
};

type Hooks = Extract<ProjectsResult, { type: "hooks" }>;

function HookList({
  label,
  rows,
  blocked = false,
}: {
  label: string;
  rows: ProjectHookRow[];
  blocked?: boolean;
}) {
  const title = useId();
  if (rows.length === 0) return null;
  return (
    <div>
      <p className="key-line" id={title}>
        {label}
      </p>
      <ol className="pi-files" aria-labelledby={title} role="list">
        {rows.map((row, index) => (
          <li key={index}>
            <div>{EVENT_LABELS[row.event]}</div>
            <div className="pi-file-name">
              {row.command === null ? (
                "Command details hidden."
              ) : (
                <code dir="ltr">{row.command}</code>
              )}
            </div>
            <div className="key-field-hint pi-file-name">
              From <code dir="ltr">{row.source}</code>
            </div>
            {row.safeguard === "nameMatch" && (
              <div className="key-field-hint">Shares a name with a built-in Vibe Work hook.</div>
            )}
            {row.safeguard === "unverified" && (
              <div className="key-field-hint">
                Vibe Work could not verify who supplied this hook.
              </div>
            )}
            {row.safeguard === "reserved" ? (
              <div className="key-field-hint">Skipped because Vibe Work uses this hook name.</div>
            ) : blocked ? (
              <div className="key-field-hint">Not running until you trust this folder.</div>
            ) : (
              row.shadowed && (
                <div className="key-field-hint">
                  Skipped because another hook has the same name.
                </div>
              )
            )}
          </li>
        ))}
      </ol>
    </div>
  );
}

function HooksError() {
  return (
    <p className="key-problem" role="alert">
      The hooks could not be read. Your hook settings are still saved. Reopen project settings to
      try again.
    </p>
  );
}

function ReadingHooks() {
  return <p aria-live="polite">Reading hooks…</p>;
}

function HookInventory({
  projectId,
  folder,
  trusted,
}: {
  projectId: string;
  folder: string;
  trusted: boolean;
}) {
  const { core } = useApp();
  const [inventory, setInventory] = useState<Hooks | "error" | null>(null);
  useEffect(() => {
    if (core === null) return;
    let current = true;
    void core
      .run({
        type: "projects",
        request: { op: "listHooks", projectId, expectedFolder: folder, trusted },
      })
      .then(
        (reply) => {
          if (current) {
            setInventory(
              reply.type === "projects" && reply.result.type === "hooks" ? reply.result : "error",
            );
          }
        },
        () => {
          if (current) setInventory("error");
        },
      );
    return () => {
      current = false;
    };
  }, [core, folder, projectId, trusted]);

  if (core === null || inventory === "error") return <HooksError />;
  if (inventory === null) return <ReadingHooks />;
  return (
    <>
      {inventory.project.length === 0 && inventory.user.length === 0 ? (
        <p className="key-field-hint">No personal or project hooks are configured here.</p>
      ) : (
        <>
          <p className="key-field-hint">
            You may see only the program name or the start of the command.
          </p>
          <HookList label="This project's hooks" rows={inventory.project} blocked={!trusted} />
          <HookList label="Your own hooks" rows={inventory.user} />
        </>
      )}
      {inventory.managed && (
        <p className="key-field-hint">Vibe Work also runs its built-in hooks.</p>
      )}
    </>
  );
}

/** Keeps the focusable region stable while the contents reload after folder trust changes. */
export function ProjectHooks({
  projectId,
  folder,
  trust,
  checkingTrust,
}: {
  projectId: string;
  folder: string;
  trust: string | null;
  checkingTrust: boolean;
}) {
  const heading = useId();
  const known = trust === "trusted" || trust === "session" || trust === "untrusted";
  return (
    <section
      className="pi-instructions"
      aria-labelledby={heading}
      tabIndex={0}
      data-testid="projects.hooks-list"
    >
      <h5 className="key-line" id={heading}>
        Hooks for new chats
      </h5>
      <p className="key-field-hint">An open chat keeps the hooks it started with.</p>
      {checkingTrust ? (
        <ReadingHooks />
      ) : known ? (
        <HookInventory
          key={trust}
          projectId={projectId}
          folder={folder}
          trusted={trust !== "untrusted"}
        />
      ) : (
        <HooksError />
      )}
    </section>
  );
}
