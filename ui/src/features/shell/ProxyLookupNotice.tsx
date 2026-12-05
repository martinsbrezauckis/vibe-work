/** Nonblocking proxy recovery using the shared notice strip and the existing Network settings page. */
import { useEffect, useState } from "react";
import { Button } from "../../components/Controls";
import type { ProxyLookupNoticeView } from "../../protocol/client/types";
import { useApp } from "./AppContext";

/** Show the current native proxy lookup failure and its recovery actions. */
export function ProxyLookupNotice() {
  const { core, shell } = useApp();
  const read = core?.client.desktop?.proxyLookupNotice;
  const [notice, setNotice] = useState<ProxyLookupNoticeView | null>(null);
  const [retrying, setRetrying] = useState(false);

  useEffect(() => {
    if (read === undefined) return;
    let live = true;
    let next: ReturnType<typeof setTimeout> | undefined;
    const poll = () => {
      void read()
        .then((value) => {
          if (live) setNotice(value);
        })
        .catch(() => undefined)
        .finally(() => {
          if (live) next = setTimeout(poll, 1000);
        });
    };
    poll();
    return () => {
      live = false;
      clearTimeout(next);
    };
  }, [read]);

  if (read === undefined || notice === null) return null;
  return (
    <section className="update-notice" data-tone="error" aria-label="Proxy did not answer">
      <div className="update-notice-text" role="status">
        <span>The proxy did not answer for {notice.host}.</span>
        <span>
          {notice.canTurnOff
            ? "Turn the proxy off in Settings to continue without it, or try again."
            : "This computer's environment sets a proxy. Try again."}
        </span>
      </div>
      <div className="update-notice-actions">
        <Button
          data-testid="shell.proxy-lookup-settings"
          shape="outlined"
          onClick={() => {
            shell.actions.openSettings("network", "network-use-proxy");
          }}
        >
          Open network settings
        </Button>
        <Button
          data-testid="shell.proxy-lookup-retry"
          shape="outlined"
          disabled={retrying}
          onClick={() => {
            setRetrying(true);
            void read(notice.id)
              .then(setNotice)
              .catch(() => undefined)
              .finally(() => {
                setRetrying(false);
              });
          }}
        >
          {retrying ? "Trying again…" : "Try again"}
        </Button>
      </div>
    </section>
  );
}
