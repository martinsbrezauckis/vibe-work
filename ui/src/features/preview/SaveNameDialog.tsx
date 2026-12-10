/**
 * Names an opaque browser choice while keeping the native page visible beside the prompt. The measured dialog
 * reserves its screen rectangle before the native viewport may appear, so the page cannot paint over the field.
 * Depends on: modal focus, native-layer reservations and the browser choice metadata. Called by: SaveVault.
 */
import { TEXT } from "../../vocabulary";
import { Button } from "../../components/Controls";
import { literalInputProps } from "../../components/inputProps";
import {
  type ReactElement,
  type SubmitEvent,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

import { reserve } from "../../components/nativeLayer";
import { Modal } from "../../components/Modal";
import type { VaultChoice } from "./browser";

const DIALOG_RESERVATION = "save-vault-dialog";

/** The Save choice's name prompt; closing it is owned by the caller so the opaque choice can be cancelled. */
export function SaveNameDialog({
  choice,
  busy,
  onClose,
  onSave,
  focusApp,
}: {
  choice: VaultChoice;
  busy: boolean;
  onClose: () => void;
  onSave: (name: string) => void;
  /** Moves the OS keyboard focus from the native page beside the prompt to the app's own window content. */
  focusApp?: () => Promise<void>;
}): ReactElement {
  const [name, setName] = useState(choice.suggestedName);
  const nameId = useId();
  const dialog = useRef<HTMLDivElement>(null);
  // The native page beside the prompt can keep the OS keyboard focus (Windows): DOM focus alone left typing and
  // Escape in the page until a click. Take the keyboard to the app once on open, then put the caret back in the field.
  const focusAppOnce = useRef(focusApp);
  useEffect(() => {
    const focusApp = focusAppOnce.current;
    if (focusApp === undefined) return;
    let open = true;
    const field = () => dialog.current?.querySelector<HTMLInputElement>("[data-vault-save-name]");
    void focusApp()
      .catch(() => undefined)
      .then(() => {
        if (open) field()?.focus();
      });
    return () => {
      open = false;
    };
    // Once per prompt: a new choice mounts a new dialog (its key is the handle).
  }, []);
  useLayoutEffect(() => {
    const element = dialog.current;
    if (element === null) return;
    const measure = () => {
      const rect = element.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) {
        delete element.dataset.nativeReady;
        reserve(DIALOG_RESERVATION, null);
        return;
      }
      reserve(DIALOG_RESERVATION, {
        x: rect.left,
        y: rect.top,
        width: rect.width,
        height: rect.height,
      });
      element.dataset.nativeReady = "true";
    };
    const resize = new ResizeObserver(measure);
    resize.observe(element);
    window.addEventListener("resize", measure);
    document.addEventListener("scroll", measure, true);
    measure();
    return () => {
      delete element.dataset.nativeReady;
      resize.disconnect();
      window.removeEventListener("resize", measure);
      document.removeEventListener("scroll", measure, true);
      reserve(DIALOG_RESERVATION, null);
    };
  }, []);
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (name.trim() !== "" && !busy) onSave(name.trim());
  };
  return (
    <Modal
      onClose={busy ? () => undefined : onClose}
      scrimTestId="preview.save-name-dialog-scrim"
      dialogRef={dialog}
      data-testid="preview.save-name-dialog-modal"
      className="modal preview-save-dialog"
      aria-labelledby="preview-save-title"
      data-native-overlay="preview-save"
    >
      <form onSubmit={submit}>
        <header>
          <h2 id="preview-save-title">Save to vault</h2>
        </header>
        <section>
          <div className="key-field">
            <label htmlFor={nameId}>Name</label>
            <div className="key-field-row">
              <input
                {...literalInputProps}
                id={nameId}
                data-testid="preview.save-name-dialog-set-name"
                data-vault-save-name
                data-dialog-initial-focus="true"
                value={name}
                maxLength={80}
                autoComplete="off"
                onChange={(event) => {
                  setName(event.target.value);
                }}
              />
            </div>
          </div>
          <p className="preview-save-hint">The selected value goes straight to your vault.</p>
        </section>
        <footer className="modal-actions">
          <Button
            data-testid="preview.save-name-dialog-tb-btn"
            type="button"

            disabled={busy}
            onClick={onClose}
          >
            Cancel
          </Button>
          <Button
            data-testid="preview.save-name-dialog-btn-primary"
            type="submit"
            variant="primary"
            data-vault-save-confirm
            disabled={busy || name.trim() === ""}
          >
            {busy ? TEXT.queueEditSaving : "Save to vault"}
          </Button>
        </footer>
      </form>
    </Modal>
  );
}
