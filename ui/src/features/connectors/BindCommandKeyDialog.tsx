/** Person-only Tools control for binding one saved key to a command MCP server's environment. Values stay in the
 * vault; this page handles only names and ids. The core confirms the exact program and grant natively. */
import { type ReactElement, useEffect, useRef, useState } from "react";

import { Button } from "../../components/Controls";
import { Modal } from "../../components/Modal";
import { Selector } from "../../components/Selector";
import type { ProjectSecretView } from "../../protocol/core";
import { problem, secrets } from "../../state/secrets";
import { TEXT } from "../../vocabulary";
import { useApp } from "../shell/AppContext";
import { KeyNotice, useKeyReadiness } from "../shell/KeyNotice";
import { useConnectorActions, useConnectors } from "./hooks";

const VARIABLE = /^[A-Za-z_][A-Za-z0-9_]*$/;

/** Person-only dialog that binds a vault entry id to one command server environment variable. */
export function BindCommandKeyDialog({
  name,
  onClose,
}: {
  name: string;
  onClose: () => void;
}): ReactElement {
  const { core } = useApp();
  const actions = useConnectorActions();
  const note = useConnectors((state) => state.note);
  const dialog = useRef<HTMLDivElement>(null);
  const [list, setList] = useState<readonly ProjectSecretView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [secretId, setSecretId] = useState("");
  const [variable, setVariable] = useState("");
  const [busy, setBusy] = useState(false);
  const vaultBlocked = useKeyReadiness("vault") !== null;

  useEffect(() => {
    if (core === null || vaultBlocked) return;
    let live = true;
    secrets(core, { op: "list" })
      .then((result) => {
        if (!live || result.kind !== "list") return;
        setList(result.unlocked ? result.secrets : null);
        setError(result.unlocked ? null : `${TEXT.vaultUnlockLabel} to choose a saved key.`);
      })
      .catch((thrown: unknown) => {
        if (live) setError(problem(thrown));
      });
    return () => {
      live = false;
    };
  }, [core, vaultBlocked]);

  const chosen = list?.some((item) => item.id === secretId) === true;
  const validVariable = VARIABLE.test(variable) && variable.length <= 128;
  return (
    <Modal
      onClose={onClose}
      scrimTestId="connectors.bind-command-key-scrim"
      dialogRef={dialog}
      data-testid="connectors.bind-command-key-modal"
      className="modal add-server"
      aria-labelledby="bind-command-key-title"
    >
      <header>
        <h2 id="bind-command-key-title">Use a saved key with {name}</h2>
      </header>
      <section>
        {vaultBlocked ? (
          <KeyNotice requirement="vault" message={`${TEXT.vaultUnlockLabel} to bind a key.`} />
        ) : null}
        <Selector
          testId="connectors.bind-command-key-secret"
          label="Saved key"
          value={secretId}
          onChange={setSecretId}
          options={[
            { value: "", label: list === null ? TEXT.vaultUnlockLabel : "Pick a key" },
            ...(list ?? []).map((item) => ({ value: item.id, label: item.name })),
          ]}
        />
        <label className="cfield">
          <span>Environment variable</span>
          <input
            data-testid="connectors.bind-command-key-variable"
            value={variable}
            placeholder="API_KEY"
            spellCheck={false}
            autoComplete="off"
            aria-invalid={variable !== "" && !validVariable}
            onChange={(event) => {
              setVariable(event.target.value);
            }}
          />
        </label>
        <p className="cmuted">
          The server program receives this key and may use or leak it. Bind it only if you trust
          that program.
        </p>
        {error === null ? null : (
          <p className="key-problem" role="alert">
            {error}
          </p>
        )}
        {note === null ? null : (
          <p className="key-problem" role="alert">
            {note}
          </p>
        )}
      </section>
      <footer className="modal-actions">
        <Button data-testid="connectors.bind-command-key-cancel" type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button
          data-testid="connectors.bind-command-key-save"
          type="button"
          variant="primary"
          disabled={!chosen || !validVariable || busy || vaultBlocked}
          onClick={() => {
            if (!actions) return;
            setBusy(true);
            void actions
              .bindCommandVaultKey(name, secretId, variable)
              .then((saved) => {
                if (saved) onClose();
              })
              .finally(() => {
                setBusy(false);
              });
          }}
        >
          Bind key
        </Button>
      </footer>
    </Modal>
  );
}
