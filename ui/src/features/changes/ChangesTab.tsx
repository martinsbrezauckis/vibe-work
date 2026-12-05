/**
 * The Changes tab body: the shown session's changes in the view its folder allows: git review
 * per hunk, turn undo without git, or an honest empty or unavailable state. Loads on show; live updates
 * come from the store (`changesUpdated` events).
 * the branch bar (Commit, Push, Create PR, Bring into main, the PR card) sits on top, and the git
 * dialogs open from here.
 * Depends on: store.ts, GitReview, TurnUndo, ConfirmBox, shell hooks, git/BranchBar, git/GitDialogs. Called by:
 * register.tsx (the panel body).
 */
import { Button } from "../../components/Controls";
import { type ReactElement, useEffect, useRef } from "react";
import { EmptyState } from "../../components/EmptyState";

import { useStore } from "../../state/createStore";
import type { Git } from "../../state/git";
import { BranchBar } from "../git/BranchBar";
import { GitDialogs } from "../git/GitDialogs";
import { useApp } from "../shell/AppContext";
import { useSessionSummaries, useShellState } from "../shell/hooks";
import { ConfirmBox } from "./ConfirmBox";
import { GitReview } from "./GitReview";
import { LineCommentsProvider } from "./LineCommentsContext";
import { LineCommentsPanel } from "./LineCommentsPanel";
import { LostBanner } from "./LostBanner";
import { completionText, historyOfferShown } from "./model";
import type { Changes } from "./store";
import { reviewPath, reviewHunk } from "./reviewTarget";
import { TurnUndo } from "./TurnUndo";

function Effects({
  git,
  changes,
  view,
  busy,
}: {
  git: Git | null;
  changes: Changes;
  view: import("../../protocol/core").ChangesView;
  busy: boolean;
}): ReactElement {
  return git === null ? (
    <TurnUndo changes={changes} view={view} busy={busy} foundRepo={false} />
  ) : (
    <EffectsWithGit git={git} changes={changes} view={view} busy={busy} />
  );
}

function EffectsWithGit({
  git,
  changes,
  view,
  busy,
}: {
  git: Git;
  changes: Changes;
  view: import("../../protocol/core").ChangesView;
  busy: boolean;
}): ReactElement {
  const foundRepo = useStore(
    git.store,
    (s) => !historyOfferShown(view, s.status[view.sessionId], s.selected[view.sessionId]),
  );
  return <TurnUndo changes={changes} view={view} busy={busy} foundRepo={foundRepo} />;
}

/** The tab. */
export function ChangesTab({ changes }: { changes: Changes }): ReactElement {
  const { git } = useApp();
  const root = useRef<HTMLDivElement>(null);
  const sessionId = useShellState((s) => s.selected);
  const view = useStore(changes.store, (s) =>
    sessionId === null ? undefined : s.views[sessionId],
  );
  const busy = useStore(changes.store, (s) =>
    sessionId === null ? false : s.busy[sessionId] === true,
  );
  const error = useStore(changes.store, (s) =>
    sessionId === null ? null : (s.error[sessionId] ?? null),
  );
  const target = useStore(changes.store, (s) =>
    sessionId === null ? undefined : s.review[sessionId],
  );
  const selected = useStore(changes.store, (s) =>
    sessionId === null ? null : s.selected[sessionId],
  );
  const targetPath =
    target?.ready === true && view !== undefined ? reviewPath(view, target.path) : null;
  const targetFile = view?.files.find((file) => file.path === targetPath);
  const hunkId =
    targetFile === undefined || target === undefined
      ? null
      : reviewHunk(targetFile, target.line)?.id;
  useEffect(() => {
    if (target?.ready !== true || targetPath === null || root.current === null) return;
    const row = [
      ...root.current.querySelectorAll<HTMLButtonElement>(".files button[data-path]"),
    ].find((element) => element.dataset["path"] === targetPath);
    if (row !== undefined) {
      row.focus({ preventScroll: true });
      row.scrollIntoView({ block: "nearest" });
      const hunk = [...root.current.querySelectorAll<HTMLElement>("[data-hunk-id]")].find(
        (element) => element.dataset["hunkId"] === hunkId,
      );
      hunk?.scrollIntoView({ block: "nearest" });
    } else {
      const diffs = [...root.current.querySelectorAll<HTMLElement>("[data-review-path]")].filter(
        (element) => element.dataset["reviewPath"] === targetPath,
      );
      const diff = (
        diffs.find((element) => Number(element.dataset["reviewLine"]) === target.line) ?? diffs[0]
      )?.querySelector<HTMLElement>(".diff");
      diff?.focus({ preventScroll: true });
      diff?.scrollIntoView({ block: "nearest" });
    }
  }, [target, targetPath, hunkId, selected]);
  const completion = useStore(changes.store, (s) =>
    sessionId === null ? undefined : s.completion[sessionId],
  );
  const badge = useSessionSummaries().find((s) => s.id === sessionId)?.badge;
  const running = badge === "run" || badge === "input";
  useEffect(() => {
    if (sessionId !== null) void changes.load(sessionId);
  }, [changes, sessionId]);

  let body: ReactElement;
  if (sessionId === null) body = <div className="empty">Choose a chat to see its changes.</div>;
  else if (view === undefined || view.mode === "unavailable") {
    // Both failed read paths use the existing retry for this chat and repository.
    if (view === undefined && error === null) body = <div className="empty">Reading changes…</div>;
    else {
      const retry = (
        <>
          {view === undefined
            ? "The changes could not be read. This read made no edits to your files."
            : "Vibe Work could not show the changes. This read made no edits to your files."}{" "}
          <Button
            data-testid="changes.changes-tab-load"
            type="button"
            appearance="link"
            onClick={() => {
              void changes.load(sessionId);
            }}
          >
            Read again
          </Button>
        </>
      );
      body =
        view === undefined ? (
          <div className="empty" data-testid="changes-read-failed">
            {retry}
          </div>
        ) : (
          <div className="empty">{retry}</div>
        );
    }
  } else if (view.mode === "git" || view.mode === "uncommitted")
    body = (
      <>
        {view.baselineLost && <LostBanner changes={changes} view={view} busy={busy} />}
        {view.mode === "uncommitted" ? (
          <LineCommentsProvider value={null}>
            <GitReview changes={changes} view={view} busy={busy} running={running} />
          </LineCommentsProvider>
        ) : (
          <GitReview changes={changes} view={view} busy={busy} running={running} />
        )}
      </>
    );
  else if (view.mode === "effects")
    body = <Effects git={git} changes={changes} view={view} busy={busy} />;
  else if (completion === "history")
    body = <p className="key-success">{completionText(completion)}</p>;
  else
    body = (
      <EmptyState glyph="check" className="empty">
        {completionText(completion) ?? "No file changes in this chat yet."}
      </EmptyState>
    );
  return (
    <div
      ref={root}
      className="changes-tab"
      data-mode={view?.mode ?? (error === null || sessionId === null ? "loading" : "failed")}
    >
      {error !== null && (
        <p className="key-problem" role="alert">
          {error}
        </p>
      )}
      {sessionId !== null && git !== null && <BranchBar git={git} sessionId={sessionId} />}
      {sessionId !== null && view?.mode === "git" && <LineCommentsPanel sessionId={sessionId} />}
      {target?.ready === true &&
        view !== undefined &&
        view.mode !== "unavailable" &&
        targetPath === null && (
          <p className="server-note" role="status">
            This change is not waiting for review any more: it was committed or undone.
          </p>
        )}
      {body}
      <ConfirmBox changes={changes} />
      {sessionId !== null && git !== null && <GitDialogs git={git} sessionId={sessionId} />}
    </div>
  );
}
