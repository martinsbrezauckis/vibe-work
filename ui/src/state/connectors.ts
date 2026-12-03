/**
 * The Connectors page's state and actions:
 * the page view from the core's `connectors` command, the filter and search, the selected tile, the add
 * dialog, and one sign-in at a time (`connectorSignIn.ts`). Sign-in pages open only through the link dialog
 * (`transcript.askLink`) and from there in the system browser; the app never loads them itself.
 * Depends on: coreStore (`run`, `listen`), shellStore (selected session, closes the page on a selection),
 * transcriptStore (link dialog), toastStore, connectorSignIn, the connector model. Called by: createApp,
 * the connector views, the `ui/connectors` route.
 * Invariants: every command a Debug API route triggers carries the Debug API origin
 * (`actions("debug-api")`), which the core records without showing a native dialog. Nothing here holds a token
 * (the core never sends one).
 */
import type {
  CommandEnvInput,
  ConnectorsRequest,
  ConnectorsResult,
  ConnectorsView,
  NewServerSecret,
} from "../protocol/core";
import { toCallError } from "../protocol/client/types";
import type { Filter } from "../features/connectors/model/view";
import { summarize } from "./sessionSummary";
import type { CoreController } from "./coreStore";
import { createStore } from "./createStore";
import type { Shell } from "./shellStore";
import type { Toasts } from "./toastStore";
import type { Transcript } from "./transcriptStore";
import { type SignIn, type Timers, createSignIns } from "./connectorSignIn";
import { TEXT, wording } from "../vocabulary";

/** Everything the page shows. */
export interface ConnectorsState {
  /** The page is shown in the content area. */
  open: boolean;
  view: ConnectorsView | null;
  loading: boolean;
  /** Why the last read failed, in Vibe's or the core's words. */
  error: string | null;
  filter: Filter;
  search: string;
  /** `c:<alias>` or `s:<server name>`. */
  selected: string | null;
  /** The add dialog is open. */
  addOpen: boolean;
  /** The server whose Remove asks for confirmation (its name), or `null`. */
  removing: string | null;
  /** What the add dialog starts with (a marketplace entry that needs a key), or `null`. */
  addPrefill: AddPrefill | null;
  /** The sign-in in progress (one at a time). */
  signIn: SignIn | null;
  /** Sign-ins Vibe asked for during a session's turn (not started here). */
  prompts: readonly SignIn[];
  /** A short outcome line ("Linear is turned off."). */
  note: string | null;
}

/** The add dialog's starting values. */
export interface AddPrefill {
  url: string;
  name: string;
  /** Start with "This server needs an API key" ticked. */
  key: boolean;
  /**
   * Start on "Command on this computer": the arguments to fill in (the program stays empty and has the focus) and
   * a hint under the Command field, or `null` for none. Opens in this mode only while Developer permissions is on.
   */
  command?: { args: readonly string[]; hint: string | null };
}

/** The key part of an `addKeyServer` request: an existing vault secret or a new one, and the header. */
export interface KeyChoice {
  secretId: string | null;
  newSecret: NewServerSecret | null;
  /** `null`: `Authorization: Bearer <key>`. */
  header: string | null;
}

/** What the person typed for a command server (`addCommandServer` / `updateCommandServer`). */
export interface CommandInput {
  /** `null`: the core derives a name from the program. */
  name: string | null;
  command: string;
  args: string[];
  /** `null`: Vibe's own folder. */
  cwd: string | null;
  env: CommandEnvInput[];
}

const INITIAL: ConnectorsState = {
  open: false,
  view: null,
  loading: false,
  error: null,
  filter: "all",
  search: "",
  selected: null,
  addOpen: false,
  removing: null,
  addPrefill: null,
  signIn: null,
  prompts: [],
  note: null,
};

/** A core sentence as the page shows it (the core's sentences start lower-case, they also go to logs). */
function sentenceOf(message: string): string {
  return message.charAt(0).toUpperCase() + message.slice(1);
}

/** The session a Mistral sign-in goes through: the shown one, else the most recently active one. */
export function contextSession(core: CoreController, shell: Shell): string | null {
  const selected = shell.store.get().selected;
  if (selected !== null) return selected;
  const state = core.store.get();
  const newest = Object.values(state.sessions)
    .map((entry) => summarize(entry, state.stuck))
    .sort((a, b) => b.bumpedAt - a.bumpedAt)[0];
  return newest?.id ?? null;
}

/** Creates the connectors controller. */
export function createConnectors(deps: {
  core: CoreController;
  shell: Shell;
  transcript: Transcript;
  toasts: Toasts;
  timers?: Timers;
  /** Hosted actions need a usable model key; local MCP reads remain available. */
  canUseKey?: () => boolean;
  /** Key-backed MCP grants need an unlocked vault, independent of model key readiness. */
  canUseVault?: () => boolean;
}) {
  const { core, shell, transcript, toasts } = deps;
  const store = createStore<ConnectorsState>(INITIAL);
  const patch = (p: Partial<ConnectorsState>) => {
    store.set((s) => ({ ...s, ...p }));
  };
  const canUseKey = deps.canUseKey ?? (() => true);
  const canUseVault = deps.canUseVault ?? (() => true);

  /** One `connectors` request with `origin`. */
  const request = async (
    // Whose action it is (the facade); the command is the window's either way.
    _origin: "ui" | "debug-api",
    req: ConnectorsRequest,
  ): Promise<ConnectorsResult> => {
    if (!canUseKey() && ["refresh", "signIn", "connect", "setConnectorOff"].includes(req.op))
      throw new Error("Mistral key required for hosted connectors");
    const result = await core.run({ type: "connectors", request: req });
    if (result.type !== "connectors") throw new Error("unexpected answer to a connectors request");
    return result.result;
  };

  /** Shows a request's view, or its error in the page. */
  const show = (result: ConnectorsResult): void => {
    if (result.kind === "view" || result.kind === "serverAdded")
      patch({ view: result.view, error: null });
  };
  const fail = (thrown: unknown, req?: ConnectorsRequest): string => {
    const error = toCallError(thrown).error;
    const hosted =
      req !== undefined && ["refresh", "signIn", "connect", "setConnectorOff"].includes(req.op);
    if (error.code === "keyService" || (hosted && !canUseKey())) {
      patch({ note: null });
      return error.message;
    }
    // Declining the native dialog is the user's own answer: no error line.
    // The core's sentences start lower-case (they also go to logs); the page shows them as sentences.
    if (error.code !== "confirmationDeclined") patch({ note: sentenceOf(error.message) });
    return error.message;
  };

  /**
   * Reads the view with the context session's live state. Every change and every finished sign-in ends
   * with it: a change's own answer is read without a session (the change went to the lobby), so showing
   * it would drop the session's statuses.
   */
  const reload = async (origin: "ui" | "debug-api"): Promise<void> => {
    patch({ loading: true });
    const sessionId = contextSession(core, shell);
    try {
      show(await request(origin, { op: "read", ...(sessionId === null ? {} : { sessionId }) }));
    } catch (thrown) {
      const error = toCallError(thrown).error;
      patch({ error: error.code === "keyService" ? null : error.message });
    } finally {
      patch({ loading: false });
    }
  };

  const signIns = createSignIns({
    core,
    store,
    transcript,
    toasts,
    request,
    show,
    reload: () => reload("ui"),
    canUseKey,
    ...(deps.timers === undefined ? {} : { timers: deps.timers }),
  });

  const actions = (origin: "ui" | "debug-api") => {
    const run = async (req: ConnectorsRequest, note: string | null): Promise<boolean> => {
      try {
        show(await request(origin, req));
        patch({ note });
        await reload(origin);
        return true;
      } catch (thrown) {
        fail(thrown, req);
        return false;
      }
    };
    /** Reads the view (with the context session's live state). */
    const load = () => reload(origin);
    return {
      /** Opens the page and reads the catalog. */
      async open(): Promise<void> {
        patch({ open: true });
        await load();
      },
      /** Reviews one catalog suggestion without starting sign-in or connecting it. */
      async review(alias: string): Promise<void> {
        patch({ open: true, filter: "all", search: "", selected: `c:${alias}` });
        await load();
      },
      close(): void {
        patch({ open: false, addOpen: false, addPrefill: null, removing: null });
      },
      load,
      /** Asks Mistral for the catalog again. */
      async refresh(): Promise<void> {
        if (!canUseKey()) return;
        const sessionId = contextSession(core, shell);
        await run({ op: "refresh", ...(sessionId === null ? {} : { sessionId }) }, null);
      },
      setFilter(filter: Filter): void {
        patch({ filter });
      },
      setSearch(search: string): void {
        patch({ search });
      },
      select(id: string | null): void {
        patch({ selected: id });
      },
      /** Opens (with optional starting values) or closes the add dialog. */
      showAdd(open: boolean, prefill: AddPrefill | null = null): void {
        patch({ addOpen: open, addPrefill: open ? prefill : null, note: null });
      },
      /** Starts a Mistral connector's sign-in through the context session. */
      signIn: (alias: string) =>
        canUseKey()
          ? signIns.connector(origin, alias, contextSession(core, shell))
          : Promise.resolve(),
      /**
       * Connects a Mistral connector that needs no sign-in through the context session (no page, no dialog from
       * the window); the board reads the session's state again, so the next message can use it.
       */
      connect: (alias: string, name: string) => {
        const sessionId = contextSession(core, shell);
        return canUseKey() && sessionId !== null
          ? run({ op: "connect", sessionId, alias }, wording(TEXT.connectorConnectedNote, { name }))
          : Promise.resolve(false);
      },
      /** Shows the sign-in page's link dialog again. */
      openPage: () => {
        signIns.openPage();
      },
      checkNow: () =>
        canUseKey() ? signIns.checkNow(origin, contextSession(core, shell)) : Promise.resolve(),
      stopWaiting: () => signIns.stop(origin),
      /** Turns a connector off (or on) for every session. */
      turnOff: (alias: string, off: boolean, name: string) =>
        canUseKey()
          ? run({ op: "setConnectorOff", alias, off }, `${name} is turned ${off ? "off" : "on"}.`)
          : Promise.resolve(false),
      /** Adds a server and starts its sign-in (one flow). Returns the saved name, or null. */
      async addServer(url: string, name: string | null): Promise<string | null> {
        try {
          const result = await request(origin, {
            op: "addServer",
            url,
            ...(name === null ? {} : { name }),
          });
          show(result);
          await reload(origin);
          if (result.kind !== "serverAdded") return null;
          patch({
            addOpen: false,
            addPrefill: null,
            selected: `s:${result.name}`,
            note: result.created ? null : `${result.name} was already added.`,
          });
          await signIns.server(origin, result.name);
          return result.name;
        } catch (thrown) {
          fail(thrown);
          return null;
        }
      },
      /**
       * Adds a server that needs no sign-in and no key: the core confirms natively and writes the entry without
       * an auth block, so no sign-in starts. Returns the saved name, or null.
       */
      async addNoAuthServer(url: string, name: string | null): Promise<string | null> {
        try {
          const result = await request(origin, {
            op: "addNoAuthServer",
            url,
            ...(name === null ? {} : { name }),
          });
          show(result);
          await reload(origin);
          if (result.kind !== "serverAdded") return null;
          patch({
            addOpen: false,
            addPrefill: null,
            selected: `s:${result.name}`,
            note: result.created ? null : `${result.name} was already added.`,
          });
          return result.name;
        } catch (thrown) {
          fail(thrown);
          return null;
        }
      },
      /**
       * Adds a command-started server under Developer permissions: the core checks, resolves the program and
       * confirms natively. Returns the saved name, or null (the reason is the page's note, and `onRefused` gets it
       * too, except when the person declined the dialog).
       */
      async addCommandServer(
        input: CommandInput,
        onRefused?: (sentence: string) => void,
      ): Promise<string | null> {
        try {
          const result = await request(origin, {
            op: "addCommandServer",
            ...(input.name === null ? {} : { name: input.name }),
            command: input.command,
            args: input.args,
            ...(input.cwd === null ? {} : { cwd: input.cwd }),
            env: input.env,
          });
          show(result);
          await reload(origin);
          if (result.kind !== "serverAdded") return null;
          patch({ addOpen: false, addPrefill: null, selected: `s:${result.name}`, note: null });
          return result.name;
        } catch (thrown) {
          fail(thrown);
          const error = toCallError(thrown).error;
          if (error.code !== "confirmationDeclined") onRefused?.(sentenceOf(error.message));
          return null;
        }
      },
      /** Saves a command server's new settings (the same checks and dialog). True when saved. */
      async updateCommandServer(name: string, input: CommandInput): Promise<boolean> {
        try {
          show(
            await request(origin, {
              op: "updateCommandServer",
              name,
              command: input.command,
              args: input.args,
              ...(input.cwd === null ? {} : { cwd: input.cwd }),
              env: input.env,
            }),
          );
          patch({ note: null });
          await reload(origin);
          return true;
        } catch (thrown) {
          fail(thrown);
          return false;
        }
      },
      /** Gives an existing command server one saved vault key after the person's native grant. */
      async bindCommandVaultKey(
        name: string,
        secretId: string,
        variable: string,
      ): Promise<boolean> {
        if (!canUseVault()) return false;
        try {
          show(await request(origin, { op: "bindCommandVaultKey", name, secretId, variable }));
          patch({ note: null });
          await reload(origin);
          return true;
        } catch (thrown) {
          fail(thrown);
          return false;
        }
      },
      /**
       * adds a server that needs an API key. The core shows the native dialog (allow until Vibe Work
       * closes / always / don't); the key stays in the vault. Returns the saved name, or null.
       */
      async addKeyServer(url: string, name: string | null, key: KeyChoice): Promise<string | null> {
        if (!canUseVault()) return null;
        try {
          const result = await request(origin, {
            op: "addKeyServer",
            url,
            ...(name === null ? {} : { name }),
            ...(key.secretId === null ? {} : { secretId: key.secretId }),
            ...(key.newSecret === null ? {} : { newSecret: key.newSecret }),
            ...(key.header === null ? {} : { header: key.header }),
          });
          show(result);
          await reload(origin);
          if (result.kind !== "serverAdded") return null;
          patch({ addOpen: false, addPrefill: null, selected: `s:${result.name}`, note: null });
          return result.name;
        } catch (thrown) {
          fail(thrown);
          return null;
        }
      },
      /** allows a key server's key again (the core shows the native dialog). */
      allowServerKey: (serverName: string) =>
        canUseVault()
          ? run({ op: "allowServerKey", name: serverName }, `${serverName} may use its key.`)
          : Promise.resolve(false),
      signInServer: (serverName: string) => signIns.server(origin, serverName),
      signOutServer: (serverName: string) =>
        run({ op: "signOutServer", name: serverName }, `Signed out of ${serverName}.`),
      /** Opens (a server name) or closes (`null`) the confirmation before a server is removed. */
      askRemoveServer(serverName: string | null): void {
        patch({ removing: serverName });
      },
      /** Removes the server at once; the window asks first (`askRemoveServer`), the Debug API does not. */
      async removeServer(serverName: string): Promise<boolean> {
        const ok = await run({ op: "removeServer", name: serverName }, `${serverName} removed.`);
        if (ok && store.get().selected === `s:${serverName}`) patch({ selected: null });
        return ok;
      },
      setServerOff: (serverName: string, off: boolean) =>
        run(
          { op: "setServerOff", name: serverName, off },
          `${serverName} is turned ${off ? "off" : "on"}.`,
        ),
      /** Opens a sign-in Vibe asked for in a session (link dialog). */
      openPrompt: (alias: string) => {
        void signIns.openPrompt(origin, alias);
      },
    };
  };

  // Picking a session in the list shows that session instead of the page.
  let selected = shell.store.get().selected;
  shell.store.subscribe(() => {
    const now = shell.store.get().selected;
    if (now !== selected && store.get().open)
      patch({ open: false, addOpen: false, addPrefill: null, removing: null });
    selected = now;
  });

  /** A recovered key can load a catalog that was held back while the vault was unavailable. */
  const onKeyReadinessChanged = (): Promise<void> =>
    store.get().open ? reload("ui") : Promise.resolve();

  return {
    store,
    actions: actions("ui"),
    debugApi: actions("debug-api"),
    onKeyReadinessChanged,
  } as const;
}

/** The connectors controller. */
export type Connectors = ReturnType<typeof createConnectors>;
