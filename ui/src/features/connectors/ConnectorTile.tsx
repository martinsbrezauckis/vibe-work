/**
 * The shared connector tile and the actions for a Mistral-hosted connector.
 * Depends on: Card, Controls, CategoryIcon, model/view and connector hooks. Called by: ConnectorsPage.
 */
import type { ReactElement, ReactNode, Ref } from "react";

import { Card } from "../../components/Card";
import { Badge, Button } from "../../components/Controls";
import { TEXT } from "../../vocabulary";
import { useKeyReadiness } from "../shell/KeyNotice";
import { CategoryIcon } from "./CategoryIcon";
import { useConnectorActions } from "./hooks";
import type { Tile } from "./model/view";

/** The same tile, status badge and action placement for hosted and local connectors. */
export function ConnectorTileCard({
  tile,
  selected,
  onSelect,
  selectRef,
  source,
  children,
  feedback,
}: {
  tile: Pick<Tile, "alias" | "meta" | "status" | "statusText">;
  selected: boolean;
  onSelect: () => void;
  selectRef?: Ref<HTMLButtonElement>;
  source: string;
  children?: ReactNode;
  feedback?: ReactNode;
}): ReactElement {
  return (
    <Card
      variant="connector"
      data-item-id={tile.alias}
      selected={selected}
      data-alias={tile.alias}
      data-status={tile.status}
    >
      <button
        ref={selectRef}
        data-testid="connectors.connector-tile-select"
        type="button"
        className="ctile-main"
        aria-pressed={selected}
        onClick={onSelect}
      >
        <span className="ctile-ico">
          <CategoryIcon name={tile.meta.category} />
        </span>
        <span className="ctile-text">
          <span className="ctile-name">{tile.meta.name}</span>
          <span className="ctile-line">{tile.meta.line}</span>
        </span>
      </button>
      <div className="ctile-foot">
        <Badge presentation="connector-status" state={tile.status}>
          {tile.statusText}
        </Badge>
        <span className="ctile-via">{source}</span>
        {tile.meta.experimental === true ? (
          <Badge presentation="connector-status">Experimental (Vibe)</Badge>
        ) : null}
        {children}
      </div>
      {feedback}
    </Card>
  );
}

/** A hosted connector and its sign-in or connection action. */
export function ConnectorTile({ tile, selected }: { tile: Tile; selected: boolean }): ReactElement {
  const actions = useConnectorActions();
  const keyBlocked = useKeyReadiness() !== null;
  return (
    <ConnectorTileCard
      tile={tile}
      selected={selected}
      onSelect={() => actions?.select(selected ? null : `c:${tile.alias}`)}
      source="via Mistral"
    >
      {tile.status === "signin" ? (
        <Button
          data-testid="connectors.connector-tile-sign-in"
          type="button"
          shape="outlined"
          disabled={keyBlocked}
          onClick={() => {
            void actions?.signIn(tile.alias);
          }}
        >
          Sign in
        </Button>
      ) : null}
      {tile.status === "connect" ? (
        <Button
          data-testid="connectors.connector-tile-connect"
          type="button"
          shape="outlined"
          disabled={keyBlocked}
          onClick={() => {
            void actions?.connect(tile.alias, tile.meta.name);
          }}
        >
          {TEXT.connectorConnect}
        </Button>
      ) : null}
    </ConnectorTileCard>
  );
}
