/** Read-only notice at the top of Chats. Depends on the native client, key setup state and the Settings route. */
import { useEffect, useState } from "react";

import { Button } from "../../components/Controls";
import type { InactiveChatHintView } from "../../protocol/client/types";
import { covers } from "../../state/keyStore";
import { useKeyUi } from "../setup/useKeys";
import { useApp } from "./AppContext";

function dismissalKey(hint: InactiveChatHintView): string {
  return `vw.inactiveChatHint.${hint.direction}`;
}

function dismissed(hint: InactiveChatHintView): boolean {
  try {
    return localStorage.getItem(dismissalKey(hint)) === hint.state;
  } catch {
    return false;
  }
}

/** Offers the sharing setting for the saved chats that this run leaves out. */
export default function InactiveChatHint() {
  const { core, shell } = useApp();
  const readHint = core?.client.inactiveChatHint;
  const pastSetup = useKeyUi((state) => state.availability !== "loading" && !covers(state));
  const [hint, setHint] = useState<InactiveChatHintView | null>(null);

  useEffect(() => {
    if (!pastSetup || readHint === undefined) return;
    let live = true;
    void readHint()
      .then((found) => {
        if (!live) return;
        const visible =
          (found?.direction === "managed" || found?.direction === "shared") && !dismissed(found);
        setHint(visible ? found : null);
      })
      .catch(() => {
        if (live) setHint(null);
      });
    return () => {
      live = false;
    };
  }, [pastSetup, readHint]);

  if (!pastSetup || hint === null) return null;

  return (
    <section className="key-line import-hint" aria-label="Chats saved elsewhere">
      <p role="status">
        {hint.direction === "managed"
          ? "You have chats saved separately from the Vibe CLI. To see them, turn on “Keep Vibe Work chats separate from the CLI” in Settings > General, then restart Vibe Work."
          : "You have chats saved with the Vibe CLI. To see them, turn off “Keep Vibe Work chats separate from the CLI” in Settings > General, then restart Vibe Work."}
      </p>
      <Button
        data-testid="shell.inactive-chat-hint-settings"
        type="button"
        shape="outlined"
        onClick={() => {
          shell.actions.openSettings("general", "cli-sharing");
        }}
      >
        Open General settings
      </Button>
      <Button
        data-testid="shell.inactive-chat-hint-dismiss"
        type="button"
        shape="outlined"
        onClick={(event) => {
          event.currentTarget.closest("aside")?.focus({ preventScroll: true });
          try {
            localStorage.setItem(dismissalKey(hint), hint.state);
          } catch {
            // The notice can still close for this visit if web storage is unavailable.
          }
          setHint(null);
        }}
      >
        Dismiss
      </Button>
    </section>
  );
}
