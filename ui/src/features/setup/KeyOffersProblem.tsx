/**
 * The line and the Try again for a failed read of the saved or importable keys. The offers keep their last good
 * values while it shows, so an empty list is never taken for "no keys" (and a key pasted again for no reason).
 * Depends on: AppContext, useKeys, fields. Called by: KeyStep, the saved Mistral keys list in Settings.
 */
import { Button } from "../../components/Controls";
import { ACT_TRY_AGAIN } from "../settings/actionLabels";
import { useApp } from "../shell/AppContext";
import { Problem } from "./fields";
import { useKeyUi } from "./useKeys";

/** Nothing unless the last read of the key offers failed. */
export function KeyOffersProblem() {
  const { keys } = useApp();
  const text = useKeyUi((s) => s.offersProblem);
  const busy = useKeyUi((s) => s.busy);
  if (keys === null || text === null) return null;
  return (
    <div className="key-offers-problem">
      <Problem text={text} />
      <div className="key-actions">
        <Button
          data-testid="setup.key-offers-retry"
          type="button"
          shape="outlined"
          disabled={busy}
          onClick={() => {
            void keys.load();
          }}
        >
          {ACT_TRY_AGAIN}
        </Button>
      </div>
    </div>
  );
}
