/**
 * The session header's PR summary for the selected chat's known branches. A click opens Changes;
 * several PRs and recorded-copy PRs open the list, while a single current-branch PR focuses its card.
 * Depends on: AppContext (`git`, `shell`), prPresentation. Called by: shell/Content (header).
 * Invariant: read only; shows nothing without a known pull request.
 */
import { Badge } from "../../components/Controls";
import { Icon } from "../../components/Icon";
import type { ReactElement } from "react";

import { useStore } from "../../state/createStore";
import type { Git } from "../../state/git";
import { announce } from "../../state/announcer";
import { useGithubReads } from "../../state/useGithubReads";
import { useApp } from "../shell/AppContext";
import { branchOf } from "./model";
import { prPresentation } from "./prPresentation";

/** The chip for `sessionId` (nothing without a core). */
export function PrChip({ sessionId }: { sessionId: string }): ReactElement | null {
  const { git } = useApp();
  return git === null ? null : <Chip git={git} sessionId={sessionId} />;
}

function Chip({ git, sessionId }: { git: Git; sessionId: string }): ReactElement | null {
  const { core, shell } = useApp();
  const { view } = useGithubReads(core);
  const list = useStore(git.store, (s) => s.lists[sessionId]);
  const card = useStore(git.store, (s) => s.cards[sessionId]);
  const status = useStore(git.store, (s) => s.status[sessionId]);
  const github =
    status?.available === true &&
    status.state?.remotes.some((remote) => remote.forge?.kind === "gitHub") === true;
  const branch = status === undefined ? null : branchOf(status);
  const single = card?.card ?? status?.pr ?? null;
  const summary = prPresentation(
    github ? (list?.cards ?? (single?.head === branch ? [single] : [])) : [],
  );
  const primary = summary.cards[0];
  if (primary === undefined) return null;
  const fetchedAtMs = list?.fetchedAtMs ?? card?.fetchedAtMs ?? 0;
  const checked =
    fetchedAtMs > 0 && view !== null && view.status !== "on"
      ? ` · checked at ${new Date(fetchedAtMs).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`
      : "";
  const title = summary.title
    .split("\n")
    .map((line) => `${line}${checked}`)
    .join("\n");
  return (
    <Badge
      data-testid="git.pr-chip-open-tab"
      type="button"
      presentation="pull-request"
      state={primary.state}
      tone={summary.tone}
      as="button"
      data-git="pr-chip"
      title={title}
      aria-label={summary.name}
      onClick={() => {
        if (summary.count > 1 || primary.head !== branch) {
          git.openPrList(sessionId, summary.expandNumber ?? primary.number);
        } else {
          git.focusPrCard(sessionId);
        }
        shell.actions.openTab("changes");
        announce(`Showing ${String(summary.count)} pull requests in the Changes tab.`);
      }}
    >
      <span className="pr-icon" aria-hidden="true">
        <Icon name="git-pull-request" size={12} />
      </span>
      <span className="pr-full">{summary.text}</span>
      <span className="pr-short" data-short={summary.short} aria-hidden="true" />
    </Badge>
  );
}
