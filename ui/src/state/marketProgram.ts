/**
 * The Marketplace actions of an entry of kind `program` (an MCP server in an app the person installs separately):
 * add it as a local command server, read the Marketplace again (Check again), open the Add dialog to give another
 * path, and show the added server's details in Connectors.
 * Depends on: connectors (the existing command-server add and the Add dialog), the program model. Called by:
 * `state/market`.
 * Invariants: adding is the Connectors flow's own `addCommandServer`, so the core's rules apply unchanged (Developer
 * permissions, the native dialog with the full path, the second check after the answer, the Debug API refused);
 * nothing here saves a server, resolves a program or looks for one (the core's Marketplace read does). The window
 * sends nothing unless the card said Ready (a found path and Developer permissions on). The Debug API's add goes
 * through its own facade (`connectors.debugApi`), never the window's, and gets the core's refusal. A refusal is
 * copied to the Marketplace's own note (the Connectors note is not shown here) and the Marketplace is read again,
 * in case the program is gone.
 */
import { addedNote, addedProgram } from "../features/marketplace/programModel";
import type { Connectors } from "./connectors";
import type { MarketState } from "./market";
import type { Store } from "./createStore";

/** What the actions need from the controller. */
export interface ProgramDeps {
  store: Store<MarketState>;
  patch: (p: Partial<MarketState>) => void;
  connectors: Connectors;
  /** Reads the Marketplace again (one read at a time; a read already running is joined). */
  reload: (origin: "ui" | "debug-api") => Promise<void>;
}

/** The actions for `origin`. */
export function programActions(deps: ProgramDeps) {
  const { store, patch, connectors, reload } = deps;
  const entryOf = (id: string) => store.get().view?.entries.find((e) => e.entry.id === id);
  const connectorsOf = (origin: "ui" | "debug-api") =>
    origin === "ui" ? connectors.actions : connectors.debugApi;
  const developerOn = () => connectors.store.get().view?.developerPermissions === true;

  return (origin: "ui" | "debug-api") => ({
    /**
     * Adds the entry's program as a command server: its name, the path the Marketplace found and its arguments, with no
     * working folder and no variables. A second click while the dialog is open or the save runs sends nothing.
     * Returns the saved name, or null (cancelled, refused or not offered).
     */
    async addProgram(id: string): Promise<string | null> {
      const e = entryOf(id);
      const program = e?.entry.program;
      if (e === undefined || program === undefined || store.get().adding !== null) return null;
      const found = e.program?.find === "found" ? e.program.path : null;
      // The window offers Add only when the card says Ready; the Debug API's add is always sent, to be refused.
      if (origin === "ui" && (found === null || !developerOn())) return null;
      patch({ adding: id, note: null });
      try {
        const name = await connectorsOf(origin).addCommandServer(
          {
            name: program.serverName,
            command: found ?? "",
            args: [...program.args],
            cwd: null,
            env: [],
          },
          (reason) => {
            patch({ note: reason });
            // The program may have gone since the Marketplace was read (the core's resolver says so): read it again.
            void reload(origin);
          },
        );
        if (name !== null) patch({ note: addedNote(e.entry.name) });
        return name;
      } finally {
        patch({ adding: null });
      }
    },

    /** Check again: reads the Marketplace again. One read at a time; an error keeps the last shown list. */
    async checkProgram(): Promise<void> {
      if (store.get().checking) return;
      patch({ checking: true });
      try {
        await reload(origin);
      } finally {
        patch({ checking: false });
      }
    },

    /**
     * Use another path…: opens Add MCP server on "Command on this computer" with the entry's name and arguments and
     * the Command field empty (it has the focus). Saves nothing. When Developer permissions is off the dialog is not
     * opened (it would start in a disabled mode): the card shows Developer settings.
     */
    async useOtherPath(id: string): Promise<boolean> {
      const program = entryOf(id)?.entry.program;
      if (program === undefined) return false;
      const a = connectorsOf(origin);
      if (!connectors.store.get().open) await a.open();
      // Checked after every wait: the permission may have been turned off meanwhile.
      if (!developerOn()) return false;
      patch({ tab: "connectors", note: null });
      a.showAdd(true, {
        url: "",
        name: program.serverName,
        key: false,
        command: { args: program.args, hint: program.pathHint ?? null },
      });
      return true;
    },

    /** Show in Connectors: the added server's details under Your MCP servers. */
    async showConnector(id: string): Promise<boolean> {
      const e = entryOf(id);
      if (e === undefined) return false;
      const server = addedProgram(
        e,
        connectors.store.get().view?.servers ?? [],
        store.get().view?.platform ?? null,
      );
      if (server === null) return false;
      patch({ tab: "connectors" });
      const a = connectorsOf(origin);
      if (!connectors.store.get().open) await a.open();
      a.select(`s:${server.name}`);
      return true;
    },
  });
}
