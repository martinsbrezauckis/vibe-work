/**
 * Session header Git facts. Uses the Git controller and core events; called by shell/Content.
 * Rechecks on mount, core changes and window focus, including folders newly put under Git.
 */
import { useEffect } from "react";
import { createStore, useStore } from "../../state/createStore";
import { CARD_POLL_MS, type GitUi } from "../../state/git";
import { useGithubReads } from "../../state/useGithubReads";
import type { GitStatusView } from "../../protocol/core";
import { useApp } from "../shell/AppContext";
import { useCoreState } from "../shell/hooks";

const NO_GIT = createStore<GitUi>({
  status: {},
  selected: {},
  cards: {},
  lists: {},
  listOpen: {},
  listShown: {},
  focusCard: {},
  autoRead: false,
  dialog: null,
  busy: {},
  notice: {},
  loadError: {},
  output: {},
  committed: {},
});
/** Follows the mounted session's folder without borrowing a Debug API request's origin. */
export function useSessionGit(sessionId: string): GitStatusView | undefined {
  const { git, core, shell } = useApp();
  const { view: reader } = useGithubReads(core);
  const autoRead = reader?.enabled === true && reader.status === "on";
  const hasOpen = useStore(git?.store ?? NO_GIT, (s) =>
    (
      s.lists[sessionId]?.cards ??
      [s.cards[sessionId]?.card ?? s.status[sessionId]?.pr].filter((card) => card != null)
    ).some((card) => card.state === "open"),
  );
  const cwd = useCoreState((s) => s.sessions[sessionId]?.session["cwd"]);
  // A chosen stored session is read once it is open: until its snapshot the core answers "not open".
  const opened = useCoreState((s) => {
    const entry = s.sessions[sessionId];
    return entry !== undefined && entry.state !== null;
  });
  const status = useStore(git?.store ?? NO_GIT, (s) => s.status[sessionId]);
  useEffect(() => {
    if (git === null || !opened) return;
    const refresh = () => {
      void git.load(sessionId, "window");
    };
    const visible = () => {
      if (document.visibilityState === "visible") refresh();
    };
    refresh();
    const stop = core?.listen((event) => {
      if (event.type === "worktreesChanged" || event.type === "gitBrowserChanged") refresh();
    });
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", visible);
    return () => {
      stop?.();
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [git, core, sessionId, cwd, opened]);
  useEffect(() => {
    git?.setAutoRead(autoRead);
    return () => {
      git?.setAutoRead(false);
    };
  }, [git, autoRead]);
  useEffect(() => {
    if (git === null || !opened || !autoRead) return;
    let live = true;
    const refresh = () => {
      void git.load(sessionId, "window").then(() => {
        if (live && shell.store.get().selected === sessionId) void git.autoList(sessionId);
      });
    };
    const refreshAfterReaderCheck = () => {
      if (core === null) return;
      void core
        .run({ type: "githubReads", request: { op: "read" } })
        .then((result) => {
          if (
            live &&
            result.type === "githubReads" &&
            result.view.enabled &&
            result.view.status === "on" &&
            shell.store.get().selected === sessionId
          )
            refresh();
        })
        .catch(() => undefined);
    };
    const visible = () => {
      if (document.visibilityState === "visible") refreshAfterReaderCheck();
    };
    refresh();
    window.addEventListener("focus", refreshAfterReaderCheck);
    document.addEventListener("visibilitychange", visible);
    return () => {
      live = false;
      window.removeEventListener("focus", refreshAfterReaderCheck);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [git, core, shell, sessionId, opened, autoRead]);
  useEffect(() => {
    if (git === null || !autoRead || !opened || !hasOpen) return;
    const timer = setInterval(() => {
      if (document.visibilityState === "visible" && shell.store.get().selected === sessionId)
        void git.autoList(sessionId);
    }, CARD_POLL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [git, shell, sessionId, opened, autoRead, hasOpen]);
  return status;
}
