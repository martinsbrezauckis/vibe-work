/**
 * The pure model of a Marketplace entry of kind `program`: an MCP server in an app the person installs separately
 * (a program on this computer that Vibe starts as a local command server). What the card says and offers in every
 * state, and which saved server counts as "this entry added".
 * Depends on: the vocabulary (the Developer permissions words), the generated core types. Called by: `model`,
 * `MarketCard`, `MarketDetail`, `marketRoutes`, tests.
 * Invariants: no side effects; the only way to add is the Connectors flow's own command (`state/market`), so every
 * rule of local servers (Developer permissions, the system dialog, the second check) applies unchanged; nothing
 * here knows a particular app: names, places and the path hint come from the catalog entry. A state never shows
 * Add while Developer permissions is off or not yet known, or when no program was found.
 */
import { TEXT } from "../../vocabulary";
import type { MarketEntryView, ProgramSpec, ServerView } from "../../protocol/core";
import { serverStatusText, serverTone } from "../connectors/model/view";

/** A status in a few words plus its tone (the same shape as `model.Status`). */
export interface ProgramStatus {
  text: string;
  tone: "ok" | "warn" | "off" | "info";
}

/** What the model needs from the rest of the app. */
export interface ProgramContext {
  /** The Connectors view has been read (Developer permissions and the added servers are known). */
  loaded: boolean;
  /** Developer permissions is on (only meaningful when `loaded`). */
  developer: boolean;
  /** The servers Vibe has. */
  servers: readonly ServerView[];
  /** This computer's platform key from the Marketplace view (`win-x64`, ...), or null. */
  platform: string | null;
  /** The Marketplace is being read again after Check again. */
  checking: boolean;
  /** The id of the program being added now (the system dialog is open or the save is running), or null. */
  adding: string | null;
}

/** What an entry's card can offer. */
export type ProgramAction = "add" | "get" | "check" | "otherPath" | "developer" | "showConnector";

/** The state of a program entry. */
export type ProgramState =
  "unknown" | "unsupported" | "added" | "needsDeveloper" | "ready" | "notFound" | "needsPath";

/** Everything the views need to draw one program entry. */
export interface ProgramInfo {
  state: ProgramState;
  status: ProgramStatus;
  /** The card's one button, or null. */
  main: ProgramAction | null;
  /** The details' buttons in order (the card's main action is among them when it has a details twin). */
  details: readonly ProgramAction[];
  /** The full path of the program when it was found and is not added yet. */
  found: string | null;
  /** The saved server that counts as this entry added. */
  server: ServerView | null;
  /** The sentence under the status in the details (not found, needs its path), or null. */
  say: string | null;
}

/** The no-installed-state message of an entry in the unknown state: nothing is offered. */
export const PROGRAM_READING = "Added servers are being read…";

/** The file name of a path (`\` also separates on Windows). */
function leaf(path: string, windows: boolean): string {
  const parts = windows ? path.split(/[\\/]/) : path.split("/");
  return parts[parts.length - 1] ?? "";
}

/** True when the platform key names Windows (file names are not case sensitive there). */
export function isWindows(platform: string | null): boolean {
  return platform?.startsWith("win-") === true;
}

/**
 * The saved server that counts as `program` added: in Vibe Work's own config, started by a program, with exactly the
 * entry's arguments and a program file named as the entry says (letter case ignored only on Windows). Its name and
 * folder do not matter, so a copy added by hand counts. A project's or a plugin's server never does. With several,
 * the one named like the entry first, then the first.
 */
export function matchingServer(
  program: ProgramSpec,
  servers: readonly ServerView[],
  windows: boolean,
): ServerView | null {
  const fold = (name: string) => (windows ? name.toLowerCase() : name);
  const names = program.programNames.map(fold);
  const found = servers.filter((s) => {
    const config = s.commandConfig;
    return (
      s.configured &&
      s.plugin === null &&
      s.transport === "stdio" &&
      config !== undefined &&
      config.args.length === program.args.length &&
      config.args.every((arg, i) => arg === program.args[i]) &&
      names.includes(fold(leaf(config.command, windows)))
    );
  });
  return found.find((s) => s.name === program.serverName) ?? found[0] ?? null;
}

/** The server an entry of kind `program` has been added as, or null (other kinds: always null). */
export function addedProgram(
  e: MarketEntryView,
  servers: readonly ServerView[],
  platform: string | null,
): ServerView | null {
  const program = e.entry.program;
  return program === undefined ? null : matchingServer(program, servers, isWindows(platform));
}

/** The status of a server Vibe has: the existing words (Connected, Added, Paused, an error) with a matching tone. */
function addedStatus(server: ServerView): ProgramStatus {
  if (server.errorKind !== "developerPermissionsOff" && server.off)
    return { text: "Turned off", tone: "off" };
  const text = serverStatusText(server);
  if (server.errorKind === "developerPermissionsOff") return { text, tone: "warn" };
  if (text === "Added") return { text, tone: "info" };
  const tone = serverTone(server);
  return { text, tone: tone === "connected" ? "ok" : tone === "off" ? "off" : "warn" };
}

/** The sentence under the status for a program that was not found in its usual place. */
export function notFoundSentence(name: string): string {
  return `${name} was not found in its usual place on this computer. Install it, then choose Check again.`;
}

/** The sentence for a system where the catalog lists no usual place. */
export function needsPathSentence(name: string): string {
  return `Vibe Work has no usual place to look for ${name} on this computer. Choose Use another path… to give its location.`;
}

/** What `e` (an entry of kind `program`) shows and offers in `ctx`. Null for the other kinds. */
export function programInfo(e: MarketEntryView, ctx: ProgramContext): ProgramInfo | null {
  const program = e.entry.program;
  if (program === undefined) return null;
  const name = e.entry.name;
  const view = e.program;
  const none = { found: null, server: null, say: null } as const;
  // No answer from the core's search (it did not finish): the app did not look, as for a system without places.
  const supported = view?.supported ?? true;
  if (!ctx.loaded) {
    // Developer permissions and the added servers are not known: nothing is offered. An unsupported computer needs
    // neither.
    return supported
      ? {
          ...none,
          state: "unknown",
          status: { text: PROGRAM_READING, tone: "off" },
          main: null,
          details: [],
        }
      : unsupported();
  }
  const server = matchingServer(program, ctx.servers, isWindows(ctx.platform));
  if (server !== null) {
    const paused = server.errorKind === "developerPermissionsOff";
    return {
      state: "added",
      status: addedStatus(server),
      main: paused ? "developer" : null,
      details: [...(paused ? (["developer"] as const) : []), "showConnector"],
      found: null,
      server,
      say: null,
    };
  }
  if (!supported) return unsupported();
  if (!ctx.developer) {
    return {
      ...none,
      state: "needsDeveloper",
      status: { text: TEXT.commandServerNeedsDeveloper, tone: "warn" },
      main: "developer",
      details: ["developer"],
    };
  }
  if (view?.find === "found" && view.path !== null) {
    return {
      ...none,
      state: "ready",
      status: { text: "Ready to add", tone: "info" },
      main: "add",
      details: ["add", "check", "otherPath"],
      found: view.path,
    };
  }
  if (view?.find === "missing") {
    return {
      ...none,
      state: "notFound",
      status: { text: "Not found", tone: "off" },
      main: "get",
      details: ["get", "check", "otherPath"],
      say: notFoundSentence(name),
    };
  }
  // The app did not look (no usual place is listed for this system): the person gives the path.
  return {
    ...none,
    state: "needsPath",
    status: { text: "Needs its path", tone: "info" },
    main: "otherPath",
    details: ["otherPath", "get"],
    say: needsPathSentence(name),
  };
}

function unsupported(): ProgramInfo {
  return {
    state: "unsupported",
    status: { text: "Not available for this computer", tone: "off" },
    main: null,
    details: [],
    found: null,
    server: null,
    say: null,
  };
}

/** The label of a button (the entry's name is the app's). */
export function programLabel(
  action: ProgramAction,
  e: MarketEntryView,
  ctx: ProgramContext,
): string {
  switch (action) {
    case "add":
      return ctx.adding === e.entry.id ? "Adding…" : "Add";
    case "get":
      return `Get ${e.entry.name}`;
    case "check":
      return ctx.checking ? "Checking…" : "Check again";
    case "otherPath":
      return "Use another path…";
    case "developer":
      return TEXT.commandServerDeveloperButton;
    case "showConnector":
      return "Show in Connectors";
  }
}

/** True when a button is disabled in `ctx` (Adding… and Checking…). */
export function programDisabled(
  action: ProgramAction,
  e: MarketEntryView,
  ctx: ProgramContext,
): boolean {
  return (action === "add" && ctx.adding === e.entry.id) || (action === "check" && ctx.checking);
}

/** The note after a program is added. */
export function addedNote(name: string): string {
  return `${name} is added. Open ${name} before you ask Vibe to use it.`;
}
