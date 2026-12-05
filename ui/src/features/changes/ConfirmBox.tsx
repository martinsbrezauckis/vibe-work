/**
 * The Changes tab's confirmations, each naming exactly what will happen: the file or lines a revert puts back,
 * files a revert deletes, what an undo restores and cannot restore (and that later turns go too), what
 * `git init` + a first commit adds.
 * Depends on: store.ts (pending confirmation, accept/cancel), components/Modal. Called by: ChangesTab.
 * Invariants: nothing is sent until the confirm button is pressed; Escape and Cancel send nothing; file
 * names are text, never rendered markup.
 */
import { Button } from "../../components/Controls";
import { type ReactElement, type ReactNode } from "react";

import { Modal } from "../../components/Modal";
import { useStore } from "../../state/createStore";
import { fileNote, hunkRange } from "./model";
import type { Confirm } from "./store";
import type { Changes } from "./store";
import { GitIdentityFields } from "../git/GitIdentityFields";
import { validIdentity } from "../../state/gitIdentity";

const SHOWN = 20;

function Paths({ paths, all = false }: { paths: readonly string[]; all?: boolean }): ReactElement {
  return (
    <ul className="mono" style={all ? { maxHeight: "12rem", overflowY: "auto" } : undefined}>
      {(all ? paths : paths.slice(0, SHOWN)).map((p) => (
        <li key={p}>{p}</li>
      ))}
      {!all && paths.length > SHOWN && <li>and {String(paths.length - SHOWN)} more</li>}
    </ul>
  );
}

function size(bytes: number): string {
  if (bytes === 0) return "0 KB";
  return bytes >= 1024 * 1024
    ? `${(bytes / (1024 * 1024)).toFixed(1)} MB`
    : `${String(Math.max(1, Math.round(bytes / 1024)))} KB`;
}

function content(confirm: Confirm): { title: string; action: string; body: ReactNode } {
  switch (confirm.kind) {
    case "keepUnseen":
      return {
        title: `Keep ${confirm.file.path} without seeing it?`,
        action: "Keep without seeing it",
        body: (
          <>
            <p>
              This change is not shown line by line ({fileNote(confirm.file)}). Keeping it accepts
              the whole file as it is now.
            </p>
            <Paths paths={[confirm.file.path]} />
          </>
        ),
      };
    case "revertFile":
      if (confirm.file.status === "renamed" && confirm.file.oldPath !== null)
        return {
          title: `Revert move of ${confirm.file.path}?`,
          action: "Revert move",
          body: (
            <>
              <p>
                {confirm.file.caseOnly
                  ? "The name will change back to:"
                  : "The file will be restored as:"}
              </p>
              <Paths paths={[confirm.file.oldPath]} all />
              {confirm.deletes.length > 0 && (
                <>
                  <p>This file will be deleted:</p>
                  <Paths paths={confirm.deletes} all />
                </>
              )}
            </>
          ),
        };
      if (confirm.deletes.length === 0)
        return {
          title: `Revert ${confirm.file.path}?`,
          action: "Revert",
          body: <p>The file goes back to how it was when the chat started.</p>,
        };
      return {
        title: `Delete ${confirm.file.path}?`,
        action: "Revert and delete",
        body: (
          <>
            <p>
              This path did not exist when the chat started. Reverting it deletes the file from the
              folder:
            </p>
            <Paths paths={confirm.deletes} all />
          </>
        ),
      };
    case "revertHunk":
      return {
        title: `Revert this change in ${confirm.file.path}?`,
        action: "Revert",
        body: (
          <p>The change to {hunkRange(confirm.hunk)} is undone. The file's other changes stay.</p>
        ),
      };
    case "revertAll":
      return {
        title: `Revert all ${String(confirm.files)} changed files?`,
        action: confirm.deletes.length > 0 ? "Revert all and delete" : "Revert all",
        body: (
          <>
            <p>
              {confirm.kept.length +
                confirm.ignored.length +
                confirm.tracked.length +
                (confirm.keptLarge?.length ?? 0) >
              0
                ? "The other files go back to how they were when the chat started."
                : "Every file goes back to how it was when the chat started."}
            </p>
            {confirm.restores.length > 0 && (
              <>
                <p>These files will be restored to their earlier version:</p>
                <Paths paths={confirm.restores} all />
              </>
            )}
            {confirm.deletes.length > 0 && (
              <>
                <p>These files will be deleted:</p>
                <Paths paths={confirm.deletes} all />
              </>
            )}
            {confirm.kept.length > 0 && (
              <>
                <p>These files stay, because they may have been here before the chat:</p>
                <Paths paths={confirm.kept} />
              </>
            )}
            {confirm.keptLarge?.map(([path, notice]) => (
              <p key={path}>{notice}</p>
            ))}
            {confirm.ignored.length > 0 && (
              <>
                <p>These files stay because git ignores them:</p>
                <Paths paths={confirm.ignored} />
              </>
            )}
            {confirm.tracked.length > 0 && (
              <>
                <p>These files stay because git tracks them:</p>
                <Paths paths={confirm.tracked} />
              </>
            )}
          </>
        ),
      };
    case "undoTurn": {
      const p = confirm.preview;
      return {
        title: `Undo turn ${String(confirm.turnNumber)}?`,
        action: "Undo turn",
        body: (
          <>
            <p>
              The chat goes back to before turn {confirm.turnNumber}
              {p.turnsRemoved > 1 ? ` (${String(p.turnsRemoved)} turns are removed)` : ""}, and your
              message is put back in the box.
            </p>
            {p.restorable.length > 0 ? (
              <>
                <p>Vibe puts these files back:</p>
                <Paths paths={p.restorable} />
              </>
            ) : (
              <p>Vibe has no saved copies to put back.</p>
            )}
            {p.notRestorable.length > 0 && (
              <>
                <p>These stay as they are now (Vibe saved no copy from before):</p>
                <Paths paths={p.notRestorable} />
              </>
            )}
          </>
        ),
      };
    }
    case "history":
      return {
        title: "Turn on version history?",
        action: "Turn on version history",
        body: (
          <>
            <p>
              Vibe Work starts keeping versions of{" "}
              <span className="mono">{confirm.plan.folder}</span> and saves a first version of{" "}
              {confirm.plan.files === 1 ? "its" : "all"} {confirm.plan.files}{" "}
              {confirm.plan.files === 1 ? "file" : "files"} ({size(confirm.plan.bytes)}). This uses
              git; nothing leaves this computer.
            </p>
            {confirm.plan.generated.length > 0 && (
              <>
                <p>These generated folders are included (there is no .gitignore for them):</p>
                <Paths paths={confirm.plan.generated} />
              </>
            )}
            {confirm.plan.large.length > 0 && (
              <>
                <p>These large files are left out:</p>
                <Paths paths={confirm.plan.large} />
              </>
            )}
            {!confirm.needsIdentity && (
              <p>
                Commit author: {confirm.identity.name} &lt;{confirm.identity.email}&gt;. These
                details are saved locally in the new repository.
              </p>
            )}
          </>
        ),
      };
  }
}

/** The pending confirmation, if any. */
export function ConfirmBox({ changes }: { changes: Changes }): ReactElement | null {
  const confirm = useStore(changes.store, (s) => s.confirm);
  if (confirm === null) return null;
  const { title, action, body } = content(confirm);
  return (
    <Modal
      onClose={() => {
        changes.cancel();
      }}
      scrimTestId="changes.confirm-box-cancel"
      data-testid="changes.confirm-box-modal"
      aria-label={title}
      data-confirm={confirm.kind}
    >
      <header>
        <h2>{title}</h2>
      </header>
      <section>
        {body}
        {confirm.kind === "history" && confirm.needsIdentity && (
          <>
            <p>
              Enter your name and email for commits. Saved in Vibe Work for future repositories and
              locally in this new repository.
            </p>
            <GitIdentityFields
              identity={confirm.identity}
              onChange={(identity) => {
                changes.editHistoryIdentity(identity);
              }}
            />
          </>
        )}
      </section>
      <footer className="modal-actions">
        <Button
          data-testid="changes.confirm-box-cancel-2"
          type="button"

          data-dialog-initial-focus="true"
          onClick={() => {
            changes.cancel();
          }}
        >
          Cancel
        </Button>
        {confirm.kind !== "keepUnseen" && confirm.kind !== "history" ? (
          <Button
            data-testid="changes.confirm-box-accept"
            shape="outlined"
            variant="danger"
            data-action="confirm"
            onClick={() => void changes.accept()}
          >
            {action}
          </Button>
        ) : (
          <Button
            data-testid="changes.confirm-box-accept"
            type="button"
            variant="primary"
            data-action="confirm"
            disabled={confirm.kind === "history" && !validIdentity(confirm.identity)}
            onClick={() => void changes.accept()}
          >
            {action}
          </Button>
        )}
      </footer>
    </Modal>
  );
}
