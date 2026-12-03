/**
 * What survives a restart: the theme, the dragged panel widths and display preferences in
 * `localStorage`, with an ordinary-preference copy in the app's settings file. Storage can
 * be missing, full or blocked (private windows, WebView policies), so every access is wrapped and
 * the app renders correctly without it.
 * Depends on: shellState types and the native preference bridge supplied by main. Called by: UI stores.
 * Invariants: reads validate what they get (a stale or tampered value falls back to the default);
 * writes never throw.
 */
import { TAB_KINDS, type Theme, type ShellState } from "./shellState";

const THEME_KEY = "vw.theme";
const WIDTHS_KEY = "vw.panelWidths";
const USAGE_KEY = "vw.statusUsage";
const FILES_KEY = "vw.openFilesIn";
const THINKING_KEY = "vw.showThinkingExpanded";
const MARKS_KEY = "vw.markVibeLines";
const SAVE_FIRST_KEY = "vw.saveBeforeSend";
const OPEN_AS_KEY = "vw.openHtmlMarkdownAs";

/** Ordinary values may survive sensitive browser-profile deletion; chat and vault keys never do. */
export const PREFERENCE_KEYS = [
  THEME_KEY,
  WIDTHS_KEY,
  USAGE_KEY,
  FILES_KEY,
  THINKING_KEY,
  MARKS_KEY,
  SAVE_FIRST_KEY,
  OPEN_AS_KEY,
  "vw.accessibility",
  "vw.notifyLevel",
  "vw.voice",
  "vw.defaultReasoning",
  "vw.errorDetail",
] as const;
type PreferenceBridge = (update?: Record<string, string>) => Promise<Record<string, string>>;
let preferenceBridge: PreferenceBridge | undefined;
let preferences: Record<string, string> = {};
let pendingPreferences: Promise<void> = Promise.resolve();
let preferenceVersion = 0;
let savingPreferences = false;

/** Loads ordinary preferences before UI stores start, falling back after at most two seconds. */
export async function initializePreferences(bridge: PreferenceBridge): Promise<void> {
  preferenceBridge = undefined;
  let active = true;
  const isActive = (): boolean => active;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const limit = new Promise<void>((resolve) => {
    timer = setTimeout(() => {
      active = false;
      console.warn("Saved preferences took too long to load; using browser settings for this run.");
      resolve();
    }, 2000);
  });
  const load = async (): Promise<void> => {
    await pendingPreferences;
    if (!isActive()) return;
    const saved = await bridge();
    if (!isActive()) return;
    const merged: Record<string, string> = {};
    for (const key of PREFERENCE_KEYS) {
      let value = saved[key];
      try {
        const local = localStorage.getItem(key);
        if (local !== null) value = local;
      } catch {
        // Web storage may be blocked; retain the native value for this attempt.
      }
      if (value !== undefined) merged[key] = value;
    }
    const changed =
      Object.keys(saved).length !== Object.keys(merged).length ||
      PREFERENCE_KEYS.some((key) => saved[key] !== merged[key]);
    if (changed) await bridge({ ...merged });
    if (!isActive()) return;
    preferences = merged;
    // Hydrate only after the native operation succeeds within the limit. A late completion cannot change the UI.
    for (const key of PREFERENCE_KEYS) {
      const value = merged[key];
      if (value === undefined) continue;
      try {
        if (localStorage.getItem(key) === null) localStorage.setItem(key, value);
      } catch {
        // The app still renders with its existing browser-storage behavior.
      }
    }
    preferenceBridge = bridge;
  };
  try {
    await Promise.race([load(), limit]);
  } finally {
    active = false;
    if (timer !== undefined) clearTimeout(timer);
  }
}

function queuePreferences(): void {
  preferenceVersion++;
  const bridge = preferenceBridge;
  if (bridge === undefined || savingPreferences) return;
  savingPreferences = true;
  // Coalesce synchronous settings changes and serialize saves; panel dragging must not flood native I/O.
  pendingPreferences = pendingPreferences.then(async () => {
    let version: number;
    do {
      version = preferenceVersion;
      try {
        await bridge({ ...preferences });
      } catch {
        // Like localStorage, unavailable persistence leaves the current window usable.
      }
    } while (version !== preferenceVersion);
    savingPreferences = false;
  });
}

/** Saves one ordinary preference in the current browser and the app's existing settings file. */
export function savePreference(key: string, value: string): void {
  if (!PREFERENCE_KEYS.some((allowed) => allowed === key)) return;
  preferences[key] = value;
  try {
    localStorage.setItem(key, value);
  } catch {
    // The native copy can still be written.
  }
  queuePreferences();
}

/** Removes an ordinary preference from both stores (for a switch that returns to its default). */
export function removePreference(key: string): void {
  if (!PREFERENCE_KEYS.some((allowed) => allowed === key)) return;
  preferences = Object.fromEntries(Object.entries(preferences).filter(([name]) => name !== key));
  try {
    localStorage.removeItem(key);
  } catch {
    // The native copy can still be written.
  }
  queuePreferences();
}

/** Waits for pending native preference writes, including before a deliberate quit. */
export function flushPreferences(): Promise<void> {
  return pendingPreferences;
}

/** The stored values, validated. */
export interface Persisted {
  theme: Theme | null;
  openFilesIn: ShellState["openFilesIn"];
  widths: ShellState["widths"];
  /** Show the context readout in the status bar (default on). */
  showUsage: boolean;
  /** Default disclosure of transcript thinking blocks (default on). */
  showThinkingExpanded: boolean;
  /** Mark the lines Vibe changes in open files (default on). */
  markVibeLines: boolean;
  /** Save edited open files before a message is sent (default on). */
  saveBeforeSend: boolean;
  /** How HTML and Markdown files open (default preview). */
  openHtmlMarkdownAs: ShellState["openHtmlMarkdownAs"];
}

/** Reads the stored theme and widths. */
export function loadPersisted(): Persisted {
  let theme: Theme | null = null;
  let widths: ShellState["widths"] = {};
  let openFilesIn: ShellState["openFilesIn"] = "tabs";
  let showUsage = true;
  let showThinkingExpanded = true;
  let markVibeLines = true;
  let saveBeforeSend = true;
  let openHtmlMarkdownAs: ShellState["openHtmlMarkdownAs"] = "preview";
  try {
    const openAs = localStorage.getItem(OPEN_AS_KEY);
    if (openAs === "code" || openAs === "side") openHtmlMarkdownAs = openAs;
    markVibeLines = localStorage.getItem(MARKS_KEY) !== "off";
    saveBeforeSend = localStorage.getItem(SAVE_FIRST_KEY) !== "off";
    openFilesIn = localStorage.getItem(FILES_KEY) === "single" ? "single" : "tabs";
    showUsage = localStorage.getItem(USAGE_KEY) !== "off";
    showThinkingExpanded = localStorage.getItem(THINKING_KEY) !== "off";
    const stored = localStorage.getItem(THEME_KEY);
    if (stored === "dark" || stored === "light") theme = stored;
    const raw = localStorage.getItem(WIDTHS_KEY);
    if (raw !== null) {
      const parsed: unknown = JSON.parse(raw);
      if (typeof parsed === "object" && parsed !== null) {
        const clean: Partial<Record<(typeof TAB_KINDS)[number], number>> = {};
        for (const kind of TAB_KINDS) {
          const value = (parsed as Record<string, unknown>)[kind];
          if (typeof value === "number" && Number.isFinite(value) && value > 0) clean[kind] = value;
        }
        widths = clean;
      }
    }
  } catch {
    // Storage unavailable or corrupt: defaults.
  }
  return {
    theme,
    widths,
    showUsage,
    showThinkingExpanded,
    openFilesIn,
    markVibeLines,
    saveBeforeSend,
    openHtmlMarkdownAs,
  };
}

/** Stores the theme and widths; failures are ignored. */
export function savePersisted(
  state: Pick<
    ShellState,
    | "theme"
    | "widths"
    | "showUsage"
    | "showThinkingExpanded"
    | "openFilesIn"
    | "markVibeLines"
    | "saveBeforeSend"
    | "openHtmlMarkdownAs"
  > & { themePreference?: Theme | "system" },
): void {
  try {
    savePreference(FILES_KEY, state.openFilesIn);
    savePreference(THEME_KEY, state.themePreference ?? state.theme);
    savePreference(WIDTHS_KEY, JSON.stringify(state.widths));
    savePreference(USAGE_KEY, state.showUsage ? "on" : "off");
    savePreference(THINKING_KEY, state.showThinkingExpanded ? "on" : "off");
    savePreference(MARKS_KEY, state.markVibeLines ? "on" : "off");
    savePreference(SAVE_FIRST_KEY, state.saveBeforeSend ? "on" : "off");
    savePreference(OPEN_AS_KEY, state.openHtmlMarkdownAs);
  } catch {
    // Not persisted; the app keeps working.
  }
}

/** The stored theme, or the system preference when no override is saved. */
export function startingTheme(stored: Theme | null): Theme {
  return (
    stored ??
    (typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: light)").matches
      ? "light"
      : "dark")
  );
}
