/**
 * The buttons and lines of a Marketplace entry of kind `program` (an MCP server in an app the person installs
 * separately): the card's one button, the details' buttons, and the found / not-found line. What each state offers
 * is decided by `programModel`; the actions are `state/market`'s.
 * Depends on: Controls, AppContext (link dialog, Settings), hooks, programModel. Called by: MarketCard, MarketDetail.
 * Invariants: Get opens the existing link dialog with the entry's own address (never the browser directly); Developer
 * settings opens Settings > Developer; Add, Use another path… and Check again call the Marketplace actions; there is no
 * dead button: every button shown does something. After Check again, focus stays on it, or moves to Add when that
 * button went away.
 */
import { Button } from "../../components/Controls";
import { type ReactElement, useEffect, useRef } from "react";

import type { MarketEntryView } from "../../protocol/core";
import { useApp } from "../shell/AppContext";
import { useMarketActions, useProgramContext } from "./hooks";
import {
  type ProgramAction,
  type ProgramContext,
  type ProgramInfo,
  programDisabled,
  programLabel,
} from "./programModel";

/** The card's one button, or nothing when the state offers none. */
export function ProgramCardButton({
  e,
  info,
  ctx,
}: {
  e: MarketEntryView;
  info: ProgramInfo;
  ctx: ProgramContext;
}): ReactElement | null {
  const actions = useMarketActions();
  const { transcript, shell } = useApp();
  const label = (action: ProgramAction) => programLabel(action, e, ctx);
  switch (info.main) {
    case "add":
      return (
        <Button
          data-testid="marketplace.market-card-program-add"
          type="button"
          shape="outlined"
          disabled={programDisabled("add", e, ctx)}
          onClick={() => void actions?.addServer(e.entry.id)}
        >
          {label("add")}
        </Button>
      );
    case "get":
      return (
        <Button
          data-testid="marketplace.market-card-program-get"
          type="button"
          shape="outlined"
          onClick={() => {
            transcript.askLink(e.entry.homepage ?? null);
          }}
        >
          {label("get")}
        </Button>
      );
    case "otherPath":
      return (
        <Button
          data-testid="marketplace.market-card-program-other-path"
          type="button"
          shape="outlined"
          onClick={() => void actions?.useOtherPath(e.entry.id)}
        >
          {label("otherPath")}
        </Button>
      );
    case "developer":
      return (
        <Button
          data-testid="marketplace.market-card-program-developer"
          type="button"
          shape="outlined"
          onClick={() => {
            shell.actions.openSettings("developer");
          }}
        >
          {label("developer")}
        </Button>
      );
    default:
      return null;
  }
}

/** The full path of a found program on the card, before Add (it wraps; it never scrolls the page sideways). */
export function ProgramFound({ info }: { info: ProgramInfo }): ReactElement | null {
  if (info.found === null) return null;
  return (
    <p className="ctile-path cmuted" data-testid="marketplace.market-card-program-found">
      Found: <span className="mono cpath">{info.found}</span>
    </p>
  );
}

/** The line under the status in the details: where it was found, or why not. A status region, so a change is read out. */
export function ProgramSaid({ info }: { info: ProgramInfo }): ReactElement {
  return (
    <div role="status" data-testid="marketplace.market-detail-program-said">
      {info.found === null ? null : (
        <p className="cmuted">
          Found: <span className="mono cpath">{info.found}</span>
        </p>
      )}
      {info.say === null ? null : <p className="cmuted">{info.say}</p>}
    </div>
  );
}

/** The details' buttons for the state, in the model's order. */
export function ProgramDetailButtons({
  e,
  info,
}: {
  e: MarketEntryView;
  info: ProgramInfo;
}): ReactElement | null {
  const actions = useMarketActions();
  const ctx = useProgramContext();
  const { transcript, shell } = useApp();
  const check = useRef<HTMLButtonElement>(null);
  const add = useRef<HTMLButtonElement>(null);
  // Set by a click on Check again; the buttons are disabled while it reads, and focus has to come back.
  const refocus = useRef(false);
  const checking = ctx.checking;
  useEffect(() => {
    if (checking || !refocus.current) return;
    refocus.current = false;
    (check.current ?? add.current)?.focus({ preventScroll: true });
  }, [checking]);
  if (info.details.length === 0) return null;
  const label = (action: ProgramAction) => programLabel(action, e, ctx);
  const button = (action: ProgramAction): ReactElement | null => {
    switch (action) {
      case "add":
        return (
          <Button
            key={action}
            ref={add}
            data-testid="marketplace.market-detail-program-add"
            type="button"
            variant="primary"
            disabled={programDisabled("add", e, ctx)}
            onClick={() => void actions?.addServer(e.entry.id)}
          >
            {label("add")}
          </Button>
        );
      case "get":
        return (
          <Button
            key={action}
            data-testid="marketplace.market-detail-program-get"
            type="button"
            variant="primary"
            onClick={() => {
              transcript.askLink(e.entry.homepage ?? null);
            }}
          >
            {label("get")}
          </Button>
        );
      case "check":
        return (
          <Button
            key={action}
            ref={check}
            data-testid="marketplace.market-detail-program-check"
            type="button"
            shape="outlined"
            disabled={programDisabled("check", e, ctx)}
            onClick={() => {
              refocus.current = true;
              void actions?.checkProgram();
            }}
          >
            {label("check")}
          </Button>
        );
      case "otherPath":
        return (
          <Button
            key={action}
            data-testid="marketplace.market-detail-program-other-path"
            type="button"
            shape="outlined"
            onClick={() => void actions?.useOtherPath(e.entry.id)}
          >
            {label("otherPath")}
          </Button>
        );
      case "developer":
        return (
          <Button
            key={action}
            data-testid="marketplace.market-detail-program-developer"
            type="button"
            variant="primary"
            onClick={() => {
              shell.actions.openSettings("developer");
            }}
          >
            {label("developer")}
          </Button>
        );
      case "showConnector":
        return (
          <Button
            key={action}
            data-testid="marketplace.market-detail-program-show"
            type="button"
            shape="outlined"
            onClick={() => void actions?.showConnector(e.entry.id)}
          >
            {label("showConnector")}
          </Button>
        );
    }
  };
  return <div className="cactions">{info.details.map(button)}</div>;
}
