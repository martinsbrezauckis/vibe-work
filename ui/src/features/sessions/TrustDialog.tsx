/**
 * The explicit "trust this folder" action. Trust lets Vibe load the folder's hooks, agents and
 * plugins, i.e. run code that comes from the folder, so it is never implied by choosing or opening
 * a folder: it is its own button with the consequences spelled out, off by default. The gate only
 * accepts folders chosen with the native picker; for any other folder the action explains why.
 * Depends on: AppContext, components/Modal. Called by: ProjectGroupView.
 * Invariants: nothing is sent until the user presses "Trust this folder"; Escape and Cancel send
 * nothing; the files Vibe reports (`detectedFiles`) are listed as text, never rendered.
 */
import { Button } from "../../components/Controls";
import { useEffect, useState } from "react";

import { Modal } from "../../components/Modal";
import { createStore, useStore } from "../../state/createStore";
import { NO_PROJECT_SETTINGS_TO_TRUST, type TrustStatus } from "../../state/sessionActions";
import { useApp } from "../shell/AppContext";

const NO_GUIDANCE = createStore<string | null>(null);

/** The dialog for one folder. */
export function TrustDialog({ cwd, onClose }: { cwd: string; onClose: () => void }) {
  const { sessions } = useApp();
  const guidance = useStore(sessions?.trustGuidance ?? NO_GUIDANCE, (value) => value);
  const [info, setInfo] = useState<TrustStatus | null>(null);
  useEffect(() => {
    let live = true;
    sessions?.trustGuidance.set(null);
    void sessions?.trustStatus(cwd).then((answer) => {
      if (live) setInfo(answer);
    });
    return () => {
      live = false;
    };
  }, [sessions, cwd]);
  const trusted = info?.status === "trusted";
  const noSettings = info !== null && !trusted && !info.canTrust;
  return (
    <Modal
      onClose={onClose}
      scrimTestId="sessions.trust-dialog-scrim"
      data-testid="sessions.trust-dialog-modal"
      aria-label="Trust this folder"
    >
      <header>
        <h2>Trust this folder&apos;s hooks, agents and plugins?</h2>
      </header>
      <section>
        <p className="mono">{cwd}</p>
        <p>
          Trusting lets Vibe load and run code that lives in this folder: its hooks (commands that
          run on events), custom agents, tools and plugins. Only trust a folder whose contents you
          wrote or have read. Without trust, Vibe still works in the folder but ignores those files.
        </p>
        {info !== null && info.files.length > 0 && (
          <>
            <p>Vibe found these files that would load:</p>
            <ul className="mono">
              {info.files.slice(0, 12).map((f) => (
                <li key={f}>{f}</li>
              ))}
            </ul>
          </>
        )}
        {noSettings && (
          <p className="key-field-hint" role="note">
            {NO_PROJECT_SETTINGS_TO_TRUST}
          </p>
        )}
        {trusted && <p>This folder is already trusted.</p>}
        {guidance !== null && (
          <p className="key-problem" role="alert">
            {guidance}
          </p>
        )}
      </section>
      <footer className="modal-actions">
        <Button
          data-testid="sessions.trust-dialog-tb-btn"
          type="button"

          data-dialog-initial-focus="true"
          onClick={onClose}
        >
          Cancel
        </Button>
        <Button
          data-testid="sessions.trust-dialog-trust"
          type="button"
          variant="primary"
          disabled={trusted || noSettings}
          onClick={() => {
            void sessions?.trust(cwd).then((ok) => {
              if (ok) onClose();
            });
          }}
        >
          Trust this folder
        </Button>
      </footer>
    </Modal>
  );
}
