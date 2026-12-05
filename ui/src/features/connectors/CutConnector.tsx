/**
 * The bundled ShellX Cut catalog entry on the Connectors page. The tile uses Marketplace's program
 * discovery and the ordinary command-server Add. The catalog notes stay in the tile's details.
 */
import { type ReactElement, useEffect, useRef, useState } from "react";

import { Button } from "../../components/Controls";
import type { CheckedCutConnector, CutConnectorReply } from "../../protocol/client/types";
import type { MarketEntryView, ServerView } from "../../protocol/core";
import { TEXT } from "../../vocabulary";
import { useMarket, useMarketActions, useProgramContext } from "../marketplace/hooks";
import { addedProgram } from "../marketplace/programModel";
import { useApp } from "../shell/AppContext";
import { useCutInstaller } from "./cutInstaller";
import { ConnectorTileCard } from "./ConnectorTile";
import { useConnectorActions, useConnectors } from "./hooks";
import { type Filter, serverStatusText, serverTone } from "./model/view";

const CUT_CHECK_FAILED =
  "ShellX Cut could not be checked. This check changed no connection settings. Try again.";
const CUT_ADD_FAILED =
  "Vibe Work could not confirm that ShellX Cut was added. Check its status in Tools and try again.";
const CUT_ID = "shellx-cut";
const CUT_DOWNLOAD_PAGE = "https://theshellx.com/download/cut";
/** Selects the ShellX Cut catalog entry in Tools. */
export const CUT_SELECTION = `p:${CUT_ID}`;

function cutEntry(entries: readonly MarketEntryView[] | undefined): MarketEntryView | undefined {
  return entries?.find(({ entry }) => entry.id === CUT_ID && entry.kind === "program");
}

/** Supply the installed program and its live server in the normal Tools view. */
export function useCutConnector() {
  const actions = useMarketActions();
  const entry = useMarket((s) => cutEntry(s.view?.entries));
  const error = useMarket((s) => s.error ?? s.view?.error ?? null);
  const ctx = useProgramContext();
  useEffect(() => {
    void actions?.load();
  }, [actions]);
  const call = useApp().core?.client.desktop?.shellxCutConnector;
  const [verified, setVerified] = useState<CutConnectorReply>({ state: "unavailable" });
  useEffect(() => {
    let active = true;
    if (call !== undefined) {
      void call("state").then(
        (reply) => {
          if (active) setVerified(reply);
        },
        () => undefined,
      );
    }
    return () => {
      active = false;
    };
  }, [call]);
  const run: CheckedCutConnector | undefined =
    call === undefined
      ? undefined
      : async (action, gesture) => {
          const reply = await call(action, gesture);
          if (reply.state !== "declined" && !(action === "off" && reply.state === "refused")) {
            setVerified(reply);
          }
          return reply;
        };
  const server = entry ? addedProgram(entry, ctx.servers, ctx.platform) : null;
  return { entry, error, server, verified, run };
}

/** The local connector uses the same search and connected/off filters as the hosted tiles. */
export function cutMatches(
  entry: MarketEntryView,
  server: ServerView | null,
  filter: Filter,
  search = "",
  verified?: CutConnectorReply,
): boolean {
  if (filter === "signin") return false;
  if (
    filter === "connected" &&
    verified?.state !== "connected" &&
    (server === null || serverTone(server) !== "connected")
  )
    return false;
  if (
    filter === "off" &&
    verified?.state !== "off" &&
    verified?.state !== "stopPending" &&
    verified?.state !== "refused" &&
    server?.off !== true &&
    server?.status !== "disabled"
  )
    return false;
  const query = search.trim().toLowerCase();
  return [entry.entry.name, entry.entry.summary, entry.entry.publisher, "Design"].some((value) =>
    value.toLowerCase().includes(query),
  );
}

/** The Cut row and its inline setup. */
export function CutConnector({
  entry,
  server,
  shown,
  verified,
  run,
}: {
  entry: MarketEntryView;
  server: ServerView | null;
  shown: boolean;
  verified: CutConnectorReply;
  run?: CheckedCutConnector | undefined;
}): ReactElement | null {
  const { market, connectors, shell, transcript, core } = useApp();
  const install = useCutInstaller(core?.client.desktop?.shellxCut);
  const actions = useConnectorActions();
  const selected = useConnectors((s) => s.selected === CUT_SELECTION);
  const [step, setStep] = useState<"missing" | "developer" | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const refocus = useRef(false);
  const select = useRef<HTMLButtonElement>(null);
  const add = useRef<HTMLButtonElement>(null);
  const check = useRef<HTMLButtonElement>(null);
  const installerButton = useRef<HTMLButtonElement>(null);
  const installerFocus = useRef<"offer" | "check" | null>(null);
  const developer = useRef<HTMLButtonElement>(null);
  const unavailable = entry.program?.supported === false;
  const connected = verified.state === "connected";
  const stopping = verified.state === "stopPending";
  const reason = "reason" in verified ? verified.reason : null;
  const missing = !connected && server === null && step === "missing";
  const needsDeveloper = server === null && step === "developer";

  useEffect(() => {
    if (busy || !refocus.current) return;
    refocus.current = false;
    (check.current ?? developer.current ?? add.current ?? select.current)?.focus({
      preventScroll: true,
    });
  }, [busy, missing, needsDeveloper, server]);

  useEffect(() => {
    if (!missing || install.busy !== null || installerFocus.current === null) return;
    const next = installerFocus.current === "check" ? check.current : installerButton.current;
    installerFocus.current = null;
    next?.focus({ preventScroll: true });
  }, [missing, install.busy, install.ready]);

  function actOnInstaller(action: "download" | "start" | "cancel", event: Event): void {
    installerFocus.current = action === "start" ? "check" : "offer";
    void install.perform(action, event);
  }

  async function addCut(gesture: Event): Promise<void> {
    if (market === null || connectors === null || inFlight.current) return;
    inFlight.current = true;
    refocus.current =
      document.activeElement === add.current || document.activeElement === check.current;
    setBusy(true);
    setNote(null);
    try {
      // Always recheck, including retries, so a stale card cannot add using a previous read.
      await market.actions.load();
      const state = market.store.get();
      const fresh = cutEntry(state.view?.entries)?.program;
      if (state.error !== null || fresh === undefined || fresh.find === "off") {
        setStep(null);
        setNote(CUT_CHECK_FAILED);
        return;
      }
      if (fresh.find === "missing" || fresh.path === null) {
        setStep("missing");
        return;
      }
      if (run !== undefined && verified.state !== "unavailable" && server === null) {
        const result = await run("add", gesture);
        if (result.state === "declined") return;
        if (result.state === "connected") {
          setStep(null);
          await connectors.actions.load();
          return;
        }
        if (result.state === "stopPending") return;
        if (result.state === "refused") setNote(result.reason);
      }
      if (connectors.store.get().view === null) await connectors.actions.load();
      const connectorView = connectors.store.get().view;
      if (connectorView === null) {
        setStep(null);
        setNote(CUT_CHECK_FAILED);
        return;
      }
      if (!connectorView.developerPermissions) {
        setStep("developer");
        return;
      }
      setStep(null);
      const name = await market.actions.addServer(CUT_ID);
      const result = market.store.get().note;
      if (name === null && result !== null) {
        const reason = result.trim().replace(/[.!?…]+$/u, "");
        setNote(
          reason === "" ? CUT_ADD_FAILED : `${reason}. Check its status in Tools and try again.`,
        );
      }
    } catch (error) {
      setNote(error instanceof Error ? error.message : CUT_ADD_FAILED);
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  if (!shown) return null;
  const status = connected
    ? "connected"
    : verified.state === "off" || stopping || reason !== null
      ? "off"
      : server
        ? serverTone(server)
        : unavailable
          ? "unavailable"
          : "connect";
  const statusText = connected
    ? "Connected"
    : reason !== null
      ? "Needs attention"
      : verified.state === "off"
        ? "Off"
        : server
          ? serverStatusText(server)
          : unavailable
            ? "Not available for this computer"
            : "Not connected";
  return (
    <section className="cgroup" aria-labelledby="cg-cut" data-category="design">
      <h3 id="cg-cut">Design</h3>
      <div className="cgrid">
        <ConnectorTileCard
          tile={{
            alias: CUT_ID,
            meta: { name: entry.entry.name, line: entry.entry.summary, category: "other" },
            status,
            statusText,
          }}
          selected={selected}
          selectRef={select}
          onSelect={() => actions?.select(selected ? null : CUT_SELECTION)}
          source="On this computer"
          feedback={
            missing ||
            needsDeveloper ||
            note !== null ||
            reason !== null ||
            server?.error != null ? (
              <div className="cnote ctile-path">
                <div role="status">
                  {missing
                    ? "ShellX Cut was not found on this computer. Install it, then choose Check again."
                    : null}
                  {needsDeveloper ? TEXT.commandServerNeedsDeveloperError : null}
                  {(note ?? reason) === null ? null : <p>{note ?? reason}</p>}
                  {missing && install.note !== null ? <p>{install.note}</p> : null}
                  {missing && install.ready !== null ? (
                    <p>
                      Version {install.ready.version} · Publisher {install.ready.publisher}
                    </p>
                  ) : null}
                  {server?.error == null ||
                  server.errorKind === "developerPermissionsOff" ? null : (
                    <p>{server.error} Try turning the server off and on again.</p>
                  )}
                </div>
                {missing ? (
                  <div className="cactions">
                    <Button
                      data-testid="connectors.cut-homepage"
                      type="button"
                      shape="outlined"
                      onClick={() => {
                        void transcript.openLink(CUT_DOWNLOAD_PAGE).then((opened) => {
                          if (!opened)
                            setNote(
                              "The download page could not be opened. This attempt started no download. Choose Get ShellX Cut again.",
                            );
                        });
                      }}
                    >
                      Get ShellX Cut
                    </Button>
                    {install.available ? (
                      <>
                        {install.ready === null ? (
                          <Button
                            ref={installerButton}
                            data-testid="connectors.cut-download"
                            type="button"
                            shape="outlined"
                            disabled={install.busy !== null}
                            onClick={(event) => {
                              actOnInstaller("download", event.nativeEvent);
                            }}
                          >
                            {install.busy === "download" ? "Downloading…" : "Download"}
                          </Button>
                        ) : (
                          <>
                            <Button
                              ref={installerButton}
                              data-testid="connectors.cut-start-installer"
                              type="button"
                              shape="outlined"
                              disabled={install.busy !== null}
                              onClick={(event) => {
                                actOnInstaller("start", event.nativeEvent);
                              }}
                            >
                              {install.busy === "start" ? "Running installer…" : "Start installer"}
                            </Button>
                            <Button
                              data-testid="connectors.cut-cancel-installer"
                              type="button"
                              shape="outlined"
                              disabled={install.busy !== null}
                              onClick={(event) => {
                                actOnInstaller("cancel", event.nativeEvent);
                              }}
                            >
                              Cancel
                            </Button>
                          </>
                        )}
                      </>
                    ) : null}
                    <Button
                      ref={check}
                      data-testid="connectors.cut-check-again"
                      type="button"
                      shape="outlined"
                      disabled={busy || install.busy !== null}
                      onClick={(event) => void addCut(event.nativeEvent)}
                    >
                      {busy ? "Checking…" : "Check again"}
                    </Button>
                  </div>
                ) : null}
                {needsDeveloper ? (
                  <Button
                    ref={developer}
                    data-testid="connectors.cut-developer-settings"
                    type="button"
                    shape="outlined"
                    onClick={() => {
                      shell.actions.openSettings("developer");
                    }}
                  >
                    {TEXT.commandServerDeveloperButton}
                  </Button>
                ) : null}
              </div>
            ) : null
          }
        >
          {(connected || stopping) && run !== undefined ? (
            <Button
              data-testid="connectors.cut-off"
              type="button"
              shape="outlined"
              onClick={(event) => {
                setNote(null);
                void run("off", event.nativeEvent)
                  .then(async (reply) => {
                    if (reply.state === "refused") setNote(reply.reason);
                    else await connectors?.actions.load();
                  })
                  .catch((error: unknown) => {
                    setNote(
                      error instanceof Error
                        ? error.message
                        : "Vibe Work could not confirm that ShellX Cut turned off. Tools still shows the last known status. Choose Turn off again.",
                    );
                  });
              }}
            >
              Turn off
            </Button>
          ) : null}
          {server === null && !connected && !stopping && !unavailable && !missing ? (
            <Button
              ref={add}
              data-testid="connectors.cut-add"
              type="button"
              shape="outlined"
              disabled={busy}
              onClick={(event) => void addCut(event.nativeEvent)}
            >
              {busy ? "Checking…" : verified.state === "off" ? "Turn on" : "Add"}
            </Button>
          ) : null}
        </ConnectorTileCard>
      </div>
    </section>
  );
}

/** Catalog details and the manual fallback for a nonstandard installation. */
export function CutConnectorDetails({ entry }: { entry: MarketEntryView }): ReactElement {
  const actions = useMarketActions();
  const { shell } = useApp();
  const developer = useConnectors((s) => s.view?.developerPermissions === true);
  return (
    <>
      <h2>{entry.entry.name}</h2>
      <p>{entry.entry.summary}</p>
      <ul className="ctools">
        {entry.entry.notes.map((note) => (
          <li key={note}>{note}</li>
        ))}
      </ul>
      {entry.program?.find === "missing" && (
        <Button
          data-testid="connectors.cut-use-other-path"
          type="button"
          shape="outlined"
          onClick={() => {
            if (developer) void actions?.useOtherPath(CUT_ID);
            else shell.actions.openSettings("developer");
          }}
        >
          {developer ? "Use another path…" : TEXT.commandServerDeveloperButton}
        </Button>
      )}
    </>
  );
}
