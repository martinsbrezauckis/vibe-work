/**
 * The PR facts shared by the chat header and session-list mark. The core list is newest first;
 * old completed PRs do not inflate a chat's visible count.
 * Depends on: core PR cards and the Git view's wording helpers. Called by: PrChip, PrTag, ui/git.
 */
import type { PrCard } from "../../protocol/core";
import { stateText, statusText } from "./model";

const BLOCKED = new Set(["changesRequested", "checksFailing", "conflicts", "mergeBlocked"]);
const WAITING = new Set(["checksPending", "reviewRequired"]);

/** The open and draft PRs, or just the newest completed PR. */
export function relevantPrs(cards: readonly PrCard[]): PrCard[] {
  const open = cards.filter((card) => card.state === "open");
  return open.length > 0 ? open : cards.slice(0, 1);
}

/** The short words that explain the most pressing state in a set of PRs. */
export function prPhrase(cards: readonly PrCard[]): string {
  if (cards.length === 1 && cards[0]?.state !== "open")
    return cards[0]?.state === "merged" ? "merged" : "closed";
  const groups = [
    [
      "blocked",
      cards.filter(
        (card) => card.state === "open" && !card.draft && BLOCKED.has(card.status.reason ?? ""),
      ),
    ],
    [
      "waiting",
      cards.filter(
        (card) => card.state === "open" && !card.draft && WAITING.has(card.status.reason ?? ""),
      ),
    ],
    [
      "ready to merge",
      cards.filter(
        (card) => card.state === "open" && !card.draft && card.status.reason === "ready",
      ),
    ],
  ] as const;
  for (const [word, group] of groups)
    if (group.length > 0) return `${String(group.length)} ${word}`;
  return `${String(cards.length)} open`;
}

/** A clipped title prevents a forge-provided name from swallowing the browser tooltip. */
function clipped(title: string): string {
  return title.length > 60 ? `${title.slice(0, 59)}…` : title;
}

/** The chip and row's shared content, with the one-PR chip wording retained. */
export function prPresentation(all: readonly PrCard[]) {
  const cards = relevantPrs(all);
  const count = cards.length;
  const phrase = prPhrase(cards);
  const first = cards[0];
  const checks =
    first === undefined || first.state !== "open" || first.draft
      ? ""
      : first.checks.failed > 0
        ? "checks failing"
        : first.checks.pending > 0
          ? "checks running"
          : first.checks.passed > 0
            ? "checks passed"
            : "";
  const text =
    first === undefined
      ? ""
      : count === 1
        ? [`PR #${String(first.number)}`, stateText(first).toLowerCase(), checks]
            .filter(Boolean)
            .join(" · ")
        : `${String(count)} PRs · ${phrase}`;
  const title = cards
    .slice(0, 5)
    .map((card) =>
      [`#${String(card.number)} ${clipped(card.title)}`, stateText(card), statusText(card)]
        .filter((part) => part !== null)
        .join(" · "),
    )
    .join("\n");
  const blocked = cards.find(
    (card) => card.state === "open" && !card.draft && BLOCKED.has(card.status.reason ?? ""),
  );
  return {
    cards,
    count,
    phrase,
    text,
    title,
    name:
      count === 1 && first !== undefined
        ? `Show PR #${String(first.number)} in Changes tab`
        : `Show ${String(count)} pull requests in Changes tab`,
    short:
      count === 1 && first !== undefined ? `PR #${String(first.number)}` : `${String(count)} PRs`,
    tone: cards.some((card) => card.checks.failed > 0) ? ("bad" as const) : ("neutral" as const),
    rowTone: cards.every((card) => card.state !== "open")
      ? ("muted" as const)
      : blocked !== undefined || cards.some((card) => card.checks.failed > 0)
        ? ("bad" as const)
        : ("neutral" as const),
    expandNumber: blocked?.number ?? first?.number ?? null,
  };
}
