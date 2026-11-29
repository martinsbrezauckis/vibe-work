/**
 * The Git panel's "Pull requests" list: every pull request of the chat's branches (its folder's and its copy's),
 * newest first, with number, title, state and the status line with its cause. Each row opens to show its
 * checks, review and mergeability; its link opens the forge page.
 * Depends on: state/git (`list`), model.ts. Called by: BranchBar.
 * Invariants: the list asks on open and polls only while automatic reads are off. The selected chat's separate
 * automatic reader supplies the list while enabled. Forge texts are rendered as text; only `https:` links open,
 * through the core's `openLink`.
 */
import { type ReactElement, useEffect, useRef } from "react";

import { Button } from "../../components/Controls";
import type { PrCard } from "../../protocol/core";
import { useStore } from "../../state/createStore";
import { CARD_POLL_MS, type Git } from "../../state/git";
import { useApp } from "../shell/AppContext";
import { toCallError } from "../../protocol/client/types";
import {
  checksText,
  fetchedText,
  httpsLink,
  mergeText,
  reviewText,
  stateText,
  statusNotes,
  statusText,
} from "./model";

/** The list for `sessionId`, closed until the person opens it. */
export function PrList({ git, sessionId }: { git: Git; sessionId: string }): ReactElement {
  const { core, toasts } = useApp();
  const open = useStore(git.store, (s) => s.listOpen[sessionId] === true);
  const shown = useStore(git.store, (s) => s.listShown[sessionId] ?? null);
  const expanded = useRef<HTMLButtonElement>(null);
  const list = useStore(git.store, (s) => s.lists[sessionId]);
  useEffect(() => {
    if (!open) return;
    if (!git.store.get().autoRead) void git.list(sessionId, true);
    const timer = setInterval(() => {
      if (!git.store.get().autoRead && document.visibilityState === "visible")
        void git.list(sessionId, true);
    }, CARD_POLL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [git, sessionId, open]);
  useEffect(() => {
    if (open && shown !== null) expanded.current?.focus({ preventScroll: true });
  }, [open, shown]);
  const visit = (card: PrCard) => {
    const link = httpsLink(card.url);
    if (link !== null)
      void core?.client.openLink(link.url).catch((thrown: unknown) => {
        toasts.push({
          kind: "error",
          bellKind: "failure",
          text: `Link not opened: ${toCallError(thrown).error.message}`,
        });
      });
  };
  return (
    <div className="pr-list" data-git="pr-list">
      <Button
        data-testid="git.pr-list-toggle"
        type="button"
        appearance="compact"
        aria-expanded={open}
        onClick={() => {
          git.setPrListOpen(sessionId, !open);
        }}
      >
        Pull requests
      </Button>
      {open && (
        <>
          {list?.cards.length === 0 && (
            <p className="cmuted">No pull requests for this chat's branches.</p>
          )}
          <ul className="pr-rows">
            {list?.cards.map((card) => (
              <li key={card.number} data-pr-number={card.number} data-item-id={String(card.number)}>
                <Button
                  ref={shown === card.number ? expanded : undefined}
                  data-testid="git.pr-list-row"
                  type="button"
                  appearance="link"
                  aria-expanded={shown === card.number}
                  onClick={() => {
                    git.setPrListShown(sessionId, shown === card.number ? null : card.number);
                  }}
                >
                  #{card.number} {card.title}
                </Button>{" "}
                <span className={`pr-state ${card.state}`}>{stateText(card)}</span>
                {statusText(card) !== null && (
                  <span className="pr-cause"> · {statusText(card)}</span>
                )}
                {shown === card.number && (
                  <ul className="pr-lines" data-git="pr-list-card">
                    {statusNotes(card).map((text) => (
                      <li key={text}>{text}</li>
                    ))}
                    <li>{checksText(card)}</li>
                    <li>{reviewText(card)}</li>
                    {mergeText(card) !== "" && <li>{mergeText(card)}</li>}
                    <li>
                      <Button
                        data-testid="git.pr-list-open"
                        type="button"
                        appearance="link"
                        title={httpsLink(card.url)?.host ?? "not https"}
                        onClick={() => {
                          visit(card);
                        }}
                      >
                        Open on GitHub
                      </Button>
                    </li>
                  </ul>
                )}
              </li>
            ))}
          </ul>
          <div className="pr-actions">
            <Button
              data-testid="git.pr-list-refresh"
              type="button"
              appearance="compact"
              onClick={() => void git.list(sessionId, true)}
            >
              Refresh
            </Button>
            {list !== undefined && (
              <span className="pr-when">
                {list.note ?? fetchedText({ ...list, card: null, openUrl: null })}
              </span>
            )}
          </div>
        </>
      )}
    </div>
  );
}
