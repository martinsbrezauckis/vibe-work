/** State for the Windows Cut offer. Reading the card never downloads or starts setup. */
import { useEffect, useRef, useState } from "react";
import type { CutInstaller, CutInstallReply } from "../../protocol/client/types";

type Operation = "download" | "start" | "cancel";
type Ready = Extract<CutInstallReply, { state: "ready" }>;

/** Track the native install offer and run the user's selected setup action. */
export function useCutInstaller(call?: CutInstaller) {
  const [available, setAvailable] = useState(false);
  const [ready, setReady] = useState<Ready | null>(null);
  const [busy, setBusy] = useState<Operation | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const active = useRef(false);

  useEffect(() => {
    let mounted = true;
    if (call !== undefined) {
      void call("state").then(
        (reply) => {
          if (mounted) setAvailable(reply.state !== "unavailable");
        },
        () => undefined,
      );
    }
    return () => {
      mounted = false;
    };
  }, [call]);

  async function perform(action: Operation, gesture: Event) {
    if (call === undefined || !available || active.current) return;
    active.current = true;
    setBusy(action);
    setNote(null);
    try {
      const reply = await call(action, gesture, action === "start" ? ready?.offer : undefined);
      setReady(reply.state === "ready" ? reply : null);
      if (reply.state === "finished") setNote("ShellX Cut setup finished. Choose Check again.");
    } catch (error) {
      setReady(null);
      setNote(
        error instanceof Error
          ? error.message
          : "ShellX Cut setup could not finish. Choose Check again to see whether it is installed.",
      );
    } finally {
      active.current = false;
      setBusy(null);
    }
  }

  return { available, ready, busy, note, perform };
}
