/**
 * A passive mark for PRs already read for a chat. It does not ask GitHub for other chats.
 * Depends on: Git store, PR presentation words, Icon. Called by: SessionRow.
 */
import type { ReactElement } from "react";

import { Icon } from "../../components/Icon";
import { useStore } from "../../state/createStore";
import type { Git } from "../../state/git";
import { branchOf } from "../git/model";
import { prPresentation } from "../git/prPresentation";
import { useApp } from "../shell/AppContext";

/** A named icon for known PRs, or nothing when this chat has no stored PR read. */
export function PrTag({ sessionId }: { sessionId: string }): ReactElement | null {
  const { git } = useApp();
  return git === null ? null : <KnownPrTag git={git} sessionId={sessionId} />;
}

function KnownPrTag({ git, sessionId }: { git: Git; sessionId: string }): ReactElement | null {
  const list = useStore(git.store, (state) => state.lists[sessionId]);
  const card = useStore(git.store, (state) => state.cards[sessionId]);
  const status = useStore(git.store, (state) => state.status[sessionId]);
  const github =
    status?.available === true &&
    status.state?.remotes.some((remote) => remote.forge?.kind === "gitHub") === true;
  const branch = status === undefined ? null : branchOf(status);
  const single = card?.card ?? status?.pr ?? null;
  const summary = prPresentation(
    github ? (list?.cards ?? (single?.head === branch ? [single] : [])) : [],
  );
  if (summary.count === 0) return null;
  const words = `${String(summary.count)} pull request${summary.count === 1 ? "" : "s"} in this chat: ${summary.phrase}`;
  return (
    <span
      className={`pr-row ${summary.rowTone}`}
      role="img"
      aria-label={words}
      title={words}
      data-testid="sessions.pr-tag"
      data-count={summary.count}
    >
      <Icon name="git-pull-request" size={14} />
    </span>
  );
}
