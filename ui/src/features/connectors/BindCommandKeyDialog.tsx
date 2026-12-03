/** Person-only Tools control for binding one saved key to a command MCP server's environment. Values stay in the
 * vault; this page handles only names and ids. The core confirms the exact program and grant natively. */
import { type ReactElement, useEffect, useMemo, useRef, useState } from "react";

import { Button } from "../../components/Controls";
import { Modal } from "../../components/Modal";
import { Selector } from "../../components/Selector";
import type { ProjectSecretView } from "../../protocol/core";
import { secrets } from "../../state/secrets";
import { TEXT } from "../../vocabulary";
import { useApp } from "../shell/AppContext";
import { KeyNotice, useKeyReadiness } from "../shell/KeyNotice";
import { useConnectorActions, useConnectors } from "./hooks";

const VARIABLE = /^[A-Za-z_][A-Za-z0-9_]*$/;
const KEY_READ_FAILED =
  "Vibe Work could not read your saved keys, so none can be picked. Nothing was changed. Try again, or cancel.";
/** How long the dialog waits for the saved-key list before it gives up and says so. */
const KEY_READ_WAIT_MS = 10_000;
const KEY_READ_TIMED_OUT =
  "Reading your saved keys took too long, so none can be picked. Nothing was changed. Try again, or cancel.";

/** What one saved-key read ended with. `read` names the read it belongs to: see `read` in the dialog. */
interface ReadOutcome {
  read: object;
  state: "locked" | "failed" | "timedOut" | "ready";
  list: readonly ProjectSecretView[] | null;
  error: string | null;
}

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
  const [outcome, setOutcome] = useState<ReadOutcome | null>(null);
  // Each Try again starts one more read.
  const [attempt, setAttempt] = useState(0);
  const [secretId, setSecretId] = useState("");
  const [variable, setVariable] = useState("");
  const [busy, setBusy] = useState(false);
  const vaultBlocked = useKeyReadiness("vault") !== null;
  // One token per read: a new core, a changed vault state or Try again makes a new one. Only an outcome that carries
  // the current token is shown, so every read starts from Reading keys and an earlier read's sentence never stays.
  const read = useMemo(() => ({ core, vaultBlocked, attempt }), [core, vaultBlocked, attempt]);
  const current = outcome?.read === read ? outcome : null;
  const listState = current?.state ?? "loading";
  const list = current?.list ?? null;
  const error = current?.error ?? null;

  useEffect(() => {
    if (core === null || vaultBlocked) return;
    let live = true;
    const finish = (next: Omit<ReadOutcome, "read">): void => {
      setOutcome({ read, ...next });
    };
    // A read that never answers ends here. Its late answer is then ignored (`live`), so it cannot replace the
    // sentence below or the result of a newer read.
    const limit = setTimeout(() => {
      live = false;
      finish({ state: "timedOut", list: null, error: KEY_READ_TIMED_OUT });
    }, KEY_READ_WAIT_MS);
    secrets(core, { op: "list" })
      .then((result) => {
        if (!live) return;
        clearTimeout(limit);
        if (result.kind !== "list") {
          finish({ state: "failed", list: null, error: KEY_READ_FAILED });
          return;
        }
        finish(
          result.unlocked
            ? { state: "ready", list: result.secrets, error: null }
            : {
                state: "locked",
                list: null,
                error: `${TEXT.vaultUnlockLabel} to choose a saved key.`,
              },
        );
      })
      .catch(() => {
        if (!live) return;
        clearTimeout(limit);
        finish({ state: "failed", list: null, error: KEY_READ_FAILED });
      });
    return () => {
      live = false;
      clearTimeout(limit);
    };
  }, [core, vaultBlocked, read]);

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
        <h2 id="bind-command-key-title">Bind a saved key to {name}?</h2>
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
            {
              value: "",
              label:
                vaultBlocked || listState === "locked"
                  ? TEXT.vaultUnlockLabel
                  : listState === "failed" || listState === "timedOut"
                    ? "Keys not loaded"
                    : listState === "loading"
                      ? "Reading keys…"
                      : "Pick a key",
            },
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
        {(listState === "timedOut" || listState === "failed") && !vaultBlocked ? (
          <Button
            data-testid="connectors.bind-command-key-retry"
            type="button"
            shape="outlined"
            onClick={() => {
              setAttempt((n) => n + 1);
              // The button leaves with the sentence: keep the keyboard focus inside the dialog.
              dialog.current?.focus();
            }}
          >
            Try again
          </Button>
        ) : null}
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
