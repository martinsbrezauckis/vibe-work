/**
 * Hooks of the Marketplace tab: its state from the marketplace controller and its actions, plus the
 * Connectors view's servers (a catalog server's live state). Without a core the state is a fixed initial one and the
 * actions are absent.
 * Depends on: AppContext, createStore, state/market, connectors hooks. Called by: the marketplace views, ToolsTabs.
 */
import { useMemo } from "react";

import { useApp } from "../shell/AppContext";
import { createStore, useStore } from "../../state/createStore";
import { OFFERS_INITIAL, type OffersState } from "../../state/installOffers";
import { MARKET_INITIAL, type Market, type MarketState } from "../../state/market";
import type { ServerView } from "../../protocol/core";
import { useConnectors } from "../connectors/hooks";
import type { ProgramContext } from "./programModel";

const NONE = createStore<MarketState>(MARKET_INITIAL);
const NO_OFFERS = createStore<OffersState>(OFFERS_INITIAL);
const NO_SERVERS: readonly ServerView[] = [];

/** Subscribes to `select(state)` of the tab (see `useStore` for the selector rule). */
export function useMarket<S>(select: (state: MarketState) => S): S {
  const { market } = useApp();
  return useStore(market?.store ?? NONE, select);
}

/** The entries' install offers (see `useStore` for the selector rule). */
export function useMarketOffers<S>(select: (state: OffersState) => S): S {
  const { market } = useApp();
  return useStore(market?.offers ?? NO_OFFERS, select);
}

/** The window's own actions, or `null` without a core. */
export function useMarketActions(): Market["actions"] | null {
  return useApp().market?.actions ?? null;
}

/** The MCP servers Vibe has (from the Connectors view). */
export function useServers(): readonly ServerView[] {
  return useConnectors((s) => s.view?.servers ?? NO_SERVERS);
}

/**
 * What an entry of kind `program` needs to know of the rest of the app: whether the Connectors view has been read
 * (Developer permissions and the added servers are known), the permission, the servers, this computer's platform and
 * the Check again / Adding… flags.
 */
export function useProgramContext(): ProgramContext {
  const servers = useServers();
  const loaded = useConnectors((s) => s.view !== null);
  const developer = useConnectors((s) => s.view?.developerPermissions === true);
  const platform = useMarket((s) => s.view?.platform ?? null);
  const checking = useMarket((s) => s.checking);
  const adding = useMarket((s) => s.adding);
  return useMemo(
    () => ({ loaded, developer, servers, platform, checking, adding }),
    [loaded, developer, servers, platform, checking, adding],
  );
}
