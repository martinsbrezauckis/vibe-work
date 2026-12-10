/**
 * Small types of the composer's state: the keys of a resendable send, a `/` menu skill, the rewind dialog and the
 * Chrome tab picker. Split from `composerStore.ts` to keep it small; the store re-exports them.
 * Depends on: the protocol types. Called by: `composerStore.ts`, the composer views and tests (through the store).
 */
import type { ChromeTab, PageTab } from "../protocol/core";

/** Message keys kept from a send that may have reached the core, reused when the same content is sent again. */
export interface ResendKeys {
  /** The content they belong to (`contentKey`). */
  content: string;
  idempotencyKey: string;
  clientUserMessageId: string;
}

/** A skill as the `/` menu lists it. */
export interface SkillEntry {
  name: string;
  description: string;
}

/** The rewind dialog. */
export interface RewindDialog {
  sessionId: string;
  entryId: string;
  /** The message being rewound to (shown in the dialog). */
  text: string;
  loading: boolean;
  /** Files Vibe will restore (`session/rewind/read`). */
  paths: readonly string[];
  hasFileChanges: boolean;
  error: string | null;
  busy: boolean;
}

/** The visible Chrome tab picker, bound to the composer that opened it. */
export interface ChromePicker {
  /** Browser explicitly chosen by the person; omitted for the original Chrome picker. */
  browser?: "Edge" | "Safari" | "Firefox" | "Vibe Work";
  builtinRows?: readonly PageTab[];
  sessionId: string;
  rows: readonly ChromeTab[];
  loading: boolean;
  error: string | null;
}
