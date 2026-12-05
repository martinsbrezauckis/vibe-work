/** Git dialog state and local edits, shared by the Git controller and its views. */
import type { BringPlanView, CommitPlanView, PrPlanView } from "../protocol/core";
import type { Store } from "./createStore";
import type { GitUi } from "./git";

/** The Commit dialog. */
export interface CommitDialog {
  kind: "commit";
  sessionId: string;
  repo: string;
  plan: CommitPlanView;
  message: string;
  /** Where the message came from (`model`, `fallback`, `user`), and a note. */
  messageFrom: "model" | "fallback" | "user" | "loading";
  messageNote: string | null;
  /** Paths left out (unticked). */
  excluded: readonly string[];
  runHooks: boolean;
  authorName: string;
  authorEmail: string;
}

/** The pull request dialog. */
export interface PrDialog {
  kind: "pr";
  sessionId: string;
  repo: string;
  plan: PrPlanView;
  title: string;
  body: string;
  base: string;
  draft: boolean;
}

/** The Bring into main dialog. */
export interface BringDialog {
  kind: "bring";
  sessionId: string;
  repo: string;
  plan: BringPlanView;
}

/** One open dialog. */
export type GitDialog = CommitDialog | PrDialog | BringDialog;

/** Creates the synchronous dialog actions on the existing Git store. */
export function createGitDialogsState(store: Store<GitUi>) {
  return {
    /** Edits the open Commit dialog. */
    editCommit(
      change: Partial<
        Pick<CommitDialog, "message" | "excluded" | "runHooks" | "authorName" | "authorEmail">
      >,
    ): void {
      store.set((s) => {
        if (s.dialog?.kind !== "commit") return s;
        const typed = change.message !== undefined ? { messageFrom: "user" as const } : {};
        return { ...s, dialog: { ...s.dialog, ...change, ...typed } };
      });
    },

    /** Edits the open PR dialog. */
    editPr(change: Partial<Pick<PrDialog, "title" | "body" | "base" | "draft">>): void {
      store.set((s) =>
        s.dialog?.kind === "pr" ? { ...s, dialog: { ...s.dialog, ...change } } : s,
      );
    },

    /** Closes the open dialog. */
    close(): void {
      store.set((s) => ({ ...s, dialog: null }));
    },
  };
}
