/**
 * The PR card under the branch bar: state, checks, review, mergeable, a
 * refresh, the forge page, and "Send failing checks to Vibe" / "Send review comments to Vibe", which put a
 * prepared message into the composer (never sent). Without a known PR, a pushed GitHub branch offers "Check for
 * a pull request".
 * Depends on: state/git, model.ts. Called by: BranchBar.
 * Invariants: manual card polling runs only while automatic list reads are off, a card is shown and the window
 * is visible (the core keeps its own floor). Links come from forge and CI data (a third
 * party): only `https:` ones open, in the system browser through the core's `openLink` (checked again in
 * Rust), with their host shown; anything else explains that the address must start with https://.
 * Card actions are branch-bound; other known PRs are shown in the read-only list.
 */
import { Button, LinkButton } from "../../components/Controls";
import { type ReactElement, useEffect, useRef, useState } from "react";

import { useStore } from "../../state/createStore";
import { CARD_POLL_MS, type Git } from "../../state/git";
import { useGithubReads } from "../../state/useGithubReads";
import { githubReadsStatus } from "../settings/GithubReadsSettings";
import { useApp } from "../shell/AppContext";
import {
  branchOf,
  checksText,
  fetchedText,
  httpsLink,
  mergeText,
  reviewText,
  stateText,
  statusNotes,
  statusText,
} from "./model";

/** The card for `sessionId`. */
export function PrCard({ git, sessionId }: { git: Git; sessionId: string }): ReactElement | null {
  const { core } = useApp();
  const cardRef = useRef<HTMLDivElement>(null);
  const view = useStore(git.store, (s) => s.cards[sessionId]);
  const status = useStore(git.store, (s) => s.status[sessionId]);
  const list = useStore(git.store, (s) => s.lists[sessionId]);
  const autoRead = useStore(git.store, (s) => s.autoRead);
  const busy = useStore(git.store, (s) => s.busy[sessionId] === true);
  const focusCard = useStore(git.store, (s) => s.focusCard[sessionId] === true);
  const branch = status === undefined ? null : branchOf(status);
  const cached = view?.card ?? status?.pr ?? null;
  const matching = list?.cards.filter((item) => item.head === branch) ?? [];
  const card =
    list === undefined
      ? cached?.head === branch
        ? cached
        : null
      : (matching.find((item) => item.state === "open") ?? matching[0] ?? null);
  const hasCard = card !== null;
  useEffect(() => {
    if (!hasCard || autoRead) return;
    const timer = setInterval(() => {
      if (document.visibilityState === "visible") void git.card(sessionId, true);
    }, CARD_POLL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [git, sessionId, hasCard, autoRead]);
  useEffect(() => {
    if (!focusCard) return;
    cardRef.current?.focus({ preventScroll: true });
    git.clearPrCardFocus(sessionId);
  }, [git, sessionId, focusCard, hasCard]);
  const github = status?.state?.remotes.some((r) => r.forge?.kind === "gitHub") ?? false;
  const pushed = status?.state?.upstream != null;
  const [refused, setRefused] = useState<string | null>(null);
  /** Opens a forge or CI address when it is https, else says why not. */
  const open = (text: string | null | undefined) => {
    const link = httpsLink(text);
    if (link === null) {
      setRefused(
        "Vibe Work opens only addresses that start with https://, so this link was not opened. Open it on GitHub yourself.",
      );
      return;
    }
    setRefused(null);
    void core?.client.openLink(link.url).catch(() => {
      setRefused("Could not open the link in your browser. Nothing was changed. Try again.");
    });
  };
  /** The host of an address for the label (empty when it is not https). */
  const host = (text: string | null | undefined) => httpsLink(text)?.host ?? "not https";
  if (card === null) {
    if (!github || !pushed) return null;
    return (
      <div className="pr-card pr-none" data-git="pr-card">
        <span>{view?.note ?? "No pull request known for this branch."}</span>
        <PrCardSettingsHint />
        <Button
          data-testid="git.pr-card-card"
          type="button"
          appearance="compact"
          disabled={busy}
          data-action="pr-refresh"
          onClick={() => void git.card(sessionId, true)}
        >
          Check for a pull request
        </Button>
        {view?.openUrl != null && (
          <Button
            data-testid="git.pr-card-open"
            type="button"
            appearance="link"
            title={host(view.openUrl)}
            onClick={() => {
              open(view.openUrl);
            }}
          >
            Open on GitHub
          </Button>
        )}
      </div>
    );
  }
  const failing = card.checks.items.filter((i) => i.outcome !== "pending");
  return (
    <div
      ref={cardRef}
      className={`pr-card pr-${card.state}`}
      data-git="pr-card"
      data-testid="git.pr-card-focus"
      data-pr-number={card.number}
      tabIndex={-1}
    >
      <div className="pr-head">
        <span className={`pr-state ${card.state}`}>{stateText(card)}</span>
        <Button
          data-testid="git.pr-card-open-2"
          type="button"
          appearance="link"
          placement="pr-title"
          title={host(card.url)}
          onClick={() => {
            open(card.url);
          }}
        >
          #{card.number} {card.title}
        </Button>
      </div>
      <ul className="pr-lines">
        {statusText(card) !== null && (
          <li
            data-git="pr-status"
            className={
              card.status.reason === "ready"
                ? "ok"
                : (card.status.reason ?? "").startsWith("checksPending") ||
                    card.status.reason === "reviewRequired"
                  ? "wait"
                  : "bad"
            }
          >
            {statusText(card)}
          </li>
        )}
        {statusNotes(card).map((text) => (
          <li key={text}>{text}</li>
        ))}
        <li
          className={
            card.checks.failed > 0
              ? "bad"
              : card.checks.pending > 0
                ? "wait"
                : card.checks.passed > 0
                  ? "ok"
                  : ""
          }
        >
          {checksText(card)}
        </li>
        <li>{reviewText(card)}</li>
        {mergeText(card) !== "" && (
          <li className={card.mergeable === "conflicting" ? "bad" : ""}>{mergeText(card)}</li>
        )}
      </ul>
      {failing.length > 0 && (
        <ul className="pr-failing">
          {failing.slice(0, 5).map((item) => (
            <li data-item-id={item.name} key={item.name}>
              {item.url === null ? (
                item.name
              ) : (
                <Button
                  data-testid="git.pr-card-open-3"
                  type="button"
                  appearance="link"
                  title={host(item.url)}
                  onClick={() => {
                    open(item.url);
                  }}
                >
                  {item.name}
                </Button>
              )}{" "}
              ({item.outcome}
              {item.url === null ? "" : `, ${host(item.url)}`})
            </li>
          ))}
        </ul>
      )}
      {refused !== null && (
        <p className="key-problem" role="alert">
          {refused}
        </p>
      )}
      <div className="pr-actions">
        {card.checks.failed > 0 && (
          <Button
            data-testid="git.pr-card-prepare"
            type="button"
            appearance="compact"
            disabled={busy}
            data-action="pr-send-checks"
            onClick={() => void git.prepare(sessionId, "checks", "ui", card.number)}
          >
            Send failing checks to Vibe
          </Button>
        )}
        {card.state === "open" && (
          <Button
            data-testid="git.pr-card-prepare-2"
            type="button"
            appearance="compact"
            disabled={busy}
            data-action="pr-send-review"
            onClick={() => void git.prepare(sessionId, "review", "ui", card.number)}
          >
            Send review comments to Vibe
          </Button>
        )}
        <Button
          data-testid="git.pr-card-card-2"
          type="button"
          appearance="compact"
          disabled={busy}
          data-action="pr-refresh"
          onClick={() => void git.card(sessionId, true)}
        >
          Refresh
        </Button>
        {view !== undefined && <span className="pr-when">{view.note ?? fetchedText(view)}</span>}
      </div>
    </div>
  );
}

/** Reader status beside the manual check when automatic PR reads are unavailable. */
function PrCardSettingsHint(): ReactElement | null {
  const { core, shell } = useApp();
  const { view } = useGithubReads(core);
  if (view === null || view.status === "starting" || view.status === "on") return null;
  const words =
    view.status === "signedIn"
      ? "Chats show their pull requests once Vibe may read GitHub with your gh login."
      : githubReadsStatus(view, false);
  return (
    <span className="pr-settings-hint">
      <span>{words}</span>{" "}
      <LinkButton
        data-testid="git.pr-card-settings"
        type="button"
        onClick={() => {
          shell.actions.openSettings("general", "gh-reads");
        }}
      >
        Open Git settings
      </LinkButton>
    </span>
  );
}
