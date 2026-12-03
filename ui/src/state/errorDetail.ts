/**
 * The "show the provider's own error text" preference: off by default, kept in
 * `localStorage` like the theme (a per-computer display choice, not Vibe config).
 * Depends on: createStore, providerError. Called by: features/settings/ErrorDetailSetting,
 * features/transcript/rows (through `useErrorText`).
 * Invariants: storage can be missing or blocked, so every access is wrapped and the default (plain)
 * applies; reads validate the stored value; writes never throw. A verified relay sentence for an
 * immutable transcript row is retained with its identity and consumed receipt across reloads.
 */
import { savePreference } from "./persist";

import { useEffect, useMemo, useRef, useState } from "react";
import { useOptionalApp } from "../features/shell/AppContext";
import { createStore, useStore } from "./createStore";
import {
  type ErrorDetailMode,
  type RelayErrorClaim,
  errorText,
  relayErrorClaim,
} from "./providerError";

const KEY = "vw.errorDetail";
const FACT_KEY = "vw.relayErrorFacts";
const MAX_FACTS = 256;
const derivedFacts = createStore<ReadonlyMap<string, RelayErrorClaim>>(new Map());

interface RelayErrorFact {
  row: string;
  receipt: string;
  errorType: string;
}

function isFact(value: unknown): value is RelayErrorFact {
  return (
    typeof value === "object" &&
    value !== null &&
    "row" in value &&
    typeof value.row === "string" &&
    "receipt" in value &&
    typeof value.receipt === "string" &&
    "errorType" in value &&
    typeof value.errorType === "string"
  );
}

function facts(): RelayErrorFact[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(FACT_KEY) ?? "[]");
    return Array.isArray(value) ? value.filter(isFact).slice(-MAX_FACTS) : [];
  } catch {
    return [];
  }
}

function rowKey(identity: ErrorRowIdentity): string {
  return JSON.stringify([identity.sessionId, identity.rowId]);
}

function hasFact(
  identity: ErrorRowIdentity,
  claim: RelayErrorClaim,
  known: RelayErrorClaim | null,
): boolean {
  const row = rowKey(identity);
  if (known?.receipt === claim.receipt && known.errorType === claim.errorType) return true;
  return facts().some(
    (fact) =>
      fact.row === row && fact.receipt === claim.receipt && fact.errorType === claim.errorType,
  );
}

function saveFact(identity: ErrorRowIdentity, claim: RelayErrorClaim): void {
  const row = rowKey(identity);
  const known = new Map(derivedFacts.get());
  known.delete(row);
  known.set(row, claim);
  if (known.size > MAX_FACTS) {
    const oldest = known.keys().next().value;
    if (oldest !== undefined) known.delete(oldest);
  }
  derivedFacts.set(known);
  try {
    const kept = facts().filter((fact) => fact.row !== row);
    localStorage.setItem(FACT_KEY, JSON.stringify([...kept, { row, ...claim }].slice(-MAX_FACTS)));
  } catch {
    // This document keeps the sentence; a reload safely falls back to upstream text.
  }
}

function load(): ErrorDetailMode {
  try {
    return localStorage.getItem(KEY) === "details" ? "details" : "plain";
  } catch {
    return "plain";
  }
}

/** The preference. */
export const errorDetail = createStore<ErrorDetailMode>(load());

/** Refreshes the import-time store after native preferences have been restored at startup. */
export function restoreErrorDetail(): void {
  errorDetail.set(load());
}

/** Sets and remembers the preference. */
export function setErrorDetail(mode: ErrorDetailMode): void {
  errorDetail.set(mode);
  try {
    savePreference(KEY, mode);
  } catch {
    // Not remembered; the choice still applies until the window closes.
  }
}

/** A displayed error's identity; only immutable transcript rows retain a consumed receipt. */
export interface ErrorRowIdentity {
  sessionId: string;
  rowId: string;
  /** Only immutable transcript rows may retain a derived sentence across reloads. */
  persistent?: boolean;
}

/** Vibe's error text as the preference says to show it, checking relay claims through the core. */
export function useErrorText(raw: string, identity?: ErrorRowIdentity): string {
  const mode = useStore(errorDetail, (m) => m);
  const core = useOptionalApp()?.core;
  const sessionId = identity?.sessionId || undefined;
  const rowId = identity?.rowId || undefined;
  const persistent = identity?.persistent === true;
  const identityKey =
    sessionId === undefined || rowId === undefined ? null : JSON.stringify([sessionId, rowId]);
  const known = useStore(derivedFacts, (value) =>
    identityKey === null ? null : (value.get(identityKey) ?? null),
  );
  const claim = useMemo(
    () => (sessionId === undefined ? null : relayErrorClaim(raw)),
    [raw, sessionId],
  );
  const key =
    sessionId === undefined || rowId === undefined ? null : JSON.stringify([sessionId, rowId, raw]);
  // A view can show the same raw error again after clearing or showing another error.
  // Treat each visible occurrence as a new receipt presentation.
  const [occurrence, setOccurrence] = useState<{ key: string | null; number: number }>({
    key: null,
    number: 0,
  });
  const [verified, setVerified] = useState<{ key: string; claim: RelayErrorClaim } | null>(null);
  const [retryRequested, setRetryRequested] = useState<{ key: string; core: object } | null>(null);
  if (occurrence.key !== key) {
    setOccurrence({ key, number: occurrence.number + 1 });
    setVerified(null);
    setRetryRequested(null);
  }
  const claimKey =
    key === null || occurrence.key !== key ? null : JSON.stringify([occurrence.number, key]);
  const [retryEpoch, setRetryEpoch] = useState(0);
  const retryCount = useRef<{ key: string; core: object; count: number } | null>(null);
  const attempt = useRef<{ key: string; core: object; promise: Promise<boolean> } | null>(null);

  useEffect(() => {
    if (retryRequested === null) return;
    const timer = window.setTimeout(() => {
      if (
        attempt.current?.key === retryRequested.key &&
        attempt.current.core === retryRequested.core
      ) {
        attempt.current = null;
        setRetryEpoch((value) => value + 1);
      }
      setRetryRequested(null);
    }, 250);
    return () => {
      window.clearTimeout(timer);
    };
  }, [retryRequested]);

  useEffect(() => {
    if (
      claimKey === null ||
      claim === null ||
      core == null ||
      sessionId === undefined ||
      rowId === undefined
    ) {
      attempt.current = null;
      retryCount.current = null;
      return;
    }
    const row = { sessionId, rowId };
    if (persistent && hasFact(row, claim, known)) return;
    if (retryCount.current?.key !== claimKey || retryCount.current.core !== core) {
      retryCount.current = { key: claimKey, core, count: 0 };
    }
    if (attempt.current?.key !== claimKey || attempt.current.core !== core) {
      const promise = core
        .run({
          type: "consumeRelayErrorReceipt",
          receipt: claim.receipt,
          sessionId,
          errorType: claim.errorType,
        })
        .then((result) => {
          const valid = result.type === "relayErrorReceipt" && result.valid;
          if (valid && persistent) saveFact(row, claim);
          return valid;
        })
        .catch(() => {
          if (
            retryCount.current?.key === claimKey &&
            retryCount.current.core === core &&
            retryCount.current.count < 1
          ) {
            retryCount.current.count++;
            setRetryRequested({ key: claimKey, core });
          }
          return false;
        });
      attempt.current = { key: claimKey, core, promise };
    }
    let active = true;
    void attempt.current.promise.then((valid) => {
      if (active) setVerified(valid ? { key: claimKey, claim } : null);
    });
    return () => {
      active = false;
    };
  }, [claim, claimKey, core, known, persistent, retryEpoch, rowId, sessionId]);

  const stored =
    persistent &&
    sessionId !== undefined &&
    rowId !== undefined &&
    claim !== null &&
    hasFact({ sessionId, rowId }, claim, known);
  return errorText(raw, mode, verified?.key === claimKey || stored ? claim : null);
}
