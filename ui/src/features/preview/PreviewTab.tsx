/**
 * Browser tab: one compact toolbar with overflow for captures, annotations, servers and activity receipts.
 * Empty server guidance lives in the page area; loaded pages never show a stale no-server message.
 * Loads the shown session's list and browser state on show; live updates come from the stores (`previewChanged`,
 * `browserChanged`). Queued and paused engines keep a visible message in the page area.
 * Depends on: store.ts, browser.ts, Toolbar, AddressBar, AgentStrip, ActionLog, Annotations, Servers, Viewport, shell
 * hooks, AppContext. Called by: register.tsx (the panel body).
 */
import { type ReactElement, useEffect, useState } from "react";

import { useStore } from "../../state/createStore";
import { pointPreview } from "../pages/point";
import { useApp } from "../shell/AppContext";
import { KeyNotice, useKeyReadiness } from "../shell/KeyNotice";
import { useShellState } from "../shell/hooks";
import { panelOwner } from "../../state/shellState";
import { ActionLog } from "./ActionLog";
import { DelegationReceipts } from "./DelegationReceipts";
import { AddressBar } from "./AddressBar";
import { BrowserOverlayLayer } from "./BrowserOverlayLayer";
import { AgentStrip } from "./AgentStrip";
import { AgentFrame, frameColour, useFrameState } from "./AgentFrame";
import { usePausedTools } from "../../state/usePausedTools";
import { runningTurnId } from "../composer/model/session";
import { sessionTitle } from "../../state/sessionSummary";
import { useCoreState } from "../shell/hooks";
import type { Capture } from "./capture";
import { CaptureMenu } from "./CaptureMenu";
import { Annotations } from "./Annotations";
import { type Browser, browserRefusalSentence } from "./browser";
import { isLocalPage } from "./browserModel";
import { PageTabs } from "./PageTabs";
import { PreviewNotes, Servers } from "./Servers";
import { SaveVault } from "./SaveVault";
import { onContextPoint } from "./contextSaveEvents";
import type { Previews } from "./store";
import { Toolbar } from "./Toolbar";
import { Viewport } from "./Viewport";

const DRAFT_SIGN_IN = "Website sign-in is temporary until you send the first message.";

/** The tab. */
export function PreviewTab({
  previews,
  browser,
  capture,
}: {
  previews: Previews;
  browser: Browser;
  /** The Capture menu. */
  capture: Capture;
}): ReactElement {
  const app = useApp();
  const vaultBlocked = useKeyReadiness("vault") !== null;
  const sessionId = useShellState(panelOwner);
  // Pointing and notes go to a chat's next message: none without a chat (the New chat screen has no session yet).
  const chat = useShellState((s) => s.selected !== null);
  const newChatOwner = useShellState((s) => s.newChatOwner);
  const [notice, setNotice] = useState<{ sessionId: string; text: string } | null>(null);
  useEffect(() => {
    if (notice === null) return;
    const timer = window.setTimeout(() => {
      setNotice(null);
    }, 6000);
    return () => {
      window.clearTimeout(timer);
    };
  }, [notice]);
  const list = useStore(previews.store, (s) =>
    sessionId === null ? undefined : s.lists[sessionId],
  );
  const busy = useStore(previews.store, (s) =>
    sessionId === null ? false : s.busy[sessionId] === true,
  );
  const error = useStore(previews.store, (s) =>
    sessionId === null ? null : (s.error[sessionId] ?? null),
  );
  const agent = useStore(browser.store, (s) =>
    sessionId === null ? undefined : s.states[sessionId],
  );
  const tabs = useStore(browser.store, (s) => (sessionId === null ? undefined : s.tabs[sessionId]));
  const agentError = useStore(browser.store, (s) =>
    sessionId === null ? null : (s.error[sessionId] ?? null),
  );
  const picking = useStore(browser.store, (s) =>
    sessionId === null ? undefined : s.picking[sessionId],
  );
  const entry = useCoreState((s) => (sessionId === null ? undefined : s.sessions[sessionId]));
  const pausedTools = usePausedTools(app.core, sessionId);
  // The chat's saved frame colour (index 0, the one default colour, unless it was set for this chat).
  const colour = useCoreState((s) =>
    sessionId === null ? undefined : s.chromeControl?.frameColours?.[sessionId],
  );
  const turnId = runningTurnId(entry?.state ?? null, entry?.session);
  const stopRequested = useStore(app.composer.store, (s) =>
    sessionId === null ? undefined : s.stopRequested[sessionId],
  );
  const stopping = stopRequested !== undefined && (turnId === null || stopRequested === turnId);
  const frame = useFrameState(
    agent,
    turnId !== null,
    pausedTools.browser !== null,
    stopping,
    sessionId,
  );
  useEffect(() => {
    if (sessionId === null) return;
    void previews.load(sessionId);
    void browser.load(sessionId);
    void browser.loadTabs(sessionId);
  }, [previews, browser, sessionId]);
  // Point Vibe at this from the page's own right-click menu, on the selection the page selected again: the app
  // preview's pick (the toolbar's), or a web page's selection-only pick. The click names the page (the session for
  // the app preview, the page key for a web page); only the page shown now answers.
  const shownTab = tabs?.find((tab) => tab.active);
  const shownWeb = shownTab?.kind === "web" ? shownTab.pageKey : null;
  const shownLocal =
    shownTab?.kind !== "web" && list?.preview?.url != null && isLocalPage(list.preview.url);
  useEffect(() => {
    if (sessionId === null || (!shownLocal && shownWeb === null)) return;
    return onContextPoint((from) => {
      const page = shownWeb ?? sessionId;
      if (from !== page) return;
      const tab = shownWeb ?? undefined;
      void pointPreview(app, sessionId, "ui", undefined, tab).then((outcome) => {
        setNotice({
          sessionId,
          text: outcome.ok ? `Added to your message: ${outcome.chip.label}` : outcome.reason,
        });
      });
    });
  }, [app, sessionId, shownLocal, shownWeb]);

  if (sessionId === null) return <div className="empty">Choose a chat to use its browser.</div>;
  const beforeChat = sessionId === newChatOwner;
  const selected = tabs?.find((tab) => tab.active);
  const webTabId = selected?.kind === "web" ? selected.pageKey : undefined;
  const selectedTabId = selected?.pageKey ?? sessionId;
  const preview = webTabId ? (selected?.preview ?? null) : (list?.preview ?? null);
  const open = preview !== null && preview.url !== null;
  const waiting = preview?.waitingForBrowser === true;
  const paused = open && preview.state === "suspended" && !waiting;
  const stopped = !webTabId && preview?.state === "stopped";
  const local = !webTabId && open && isLocalPage(preview.url);
  const rawError = error ?? agentError;
  const shownError = rawError === null ? null : (browserRefusalSentence(rawError) ?? rawError);
  const servers =
    list === undefined ? (
      <div className="empty">Reading this chat's servers…</div>
    ) : (
      <Servers sessionId={sessionId} list={list} previews={previews} busy={busy} />
    );
  return (
    <div
      className="preview-tab"
      data-open={open}
      data-agent-frame={frame}
      style={{ "--agent-frame": frameColour(colour) } as React.CSSProperties}
    >
      <BrowserOverlayLayer
        previews={previews}
        sessionId={sessionId}
        {...(webTabId ? { tabId: webTabId } : {})}
        pageUrl={preview?.url ?? null}
      />
      <PageTabs
        key={`tabs-${sessionId}`}
        browser={browser}
        sessionId={sessionId}
        tabs={tabs ?? []}
        busy={busy}
      />
      {beforeChat && (
        <p className="preview-focus" role="note" aria-label={DRAFT_SIGN_IN}>
          {DRAFT_SIGN_IN}
        </p>
      )}
      {agent?.pendingNativeClick && (
        <p className="preview-focus" role="status">
          {agent.pendingNativeClick}
        </p>
      )}
      <Toolbar
        key={`toolbar-${sessionId}`}
        previews={previews}
        browser={browser}
        {...(webTabId ? { webTabId } : {})}
        preview={preview}
        sessionId={sessionId}
        busy={busy}
        error={shownError}
        share={() => {
          void app.core
            ?.run(
              { type: "browser", request: { op: "share", pageKey: selectedTabId } },
              { origin: "window" },
            )
            .catch((error: unknown) => {
              setNotice({
                sessionId,
                text:
                  error instanceof Error ? error.message : "Could not share this page. Try again.",
              });
            });
        }}
        address={
          <AddressBar
            key={selectedTabId}
            previews={previews}
            browser={browser}
            {...(webTabId ? { webTabId } : {})}
            sessionId={sessionId}
            url={preview?.url ?? ""}
            title={preview?.title ?? null}
            loading={preview?.loading ?? false}
            busy={busy}
            waiting={waiting}
          />
        }
        activity={<AgentStrip state={agent} />}
        save={(collapsed, close, visible) =>
          open && (
            <SaveVault
              browser={browser}
              sessionId={sessionId}
              tabId={selectedTabId}
              disabled={busy}
              compact
              collapsed={collapsed}
              onChoose={close}
              onNotice={(text) => {
                setNotice({ sessionId, text });
              }}
              visible={visible}
            />
          )
        }
        capture={
          open && (
            <CaptureMenu
              capture={capture}
              sessionId={sessionId}
              tabId={selectedTabId}
              compact
              reveal={(path) => void app.sessions?.revealPath(path)}
            />
          )
        }
        annotate={
          local && chat && picking === undefined
            ? (mode) => {
                void browser.annotate(sessionId, mode);
              }
            : null
        }
        actions={
          <>
            {open && (
              <div role="menu" aria-label="Capture actions">
                <CaptureMenu
                  capture={capture}
                  sessionId={sessionId}
                  tabId={selectedTabId}
                  compact
                  reveal={(path) => void app.sessions?.revealPath(path)}
                />
              </div>
            )}
            <ActionLog log={agent?.log ?? []} expanded />
            <DelegationReceipts receipts={agent?.receipts ?? []} expanded />
            {(agent?.log.length ?? 0) === 0 && (agent?.receipts.length ?? 0) === 0 && (
              <p className="empty">No browser actions yet.</p>
            )}
            {open && vaultBlocked && (
              <KeyNotice
                requirement="vault"
                message="Saving page values uses your vault to keep them encrypted."
              />
            )}
          </>
        }
        servers={
          webTabId || list === undefined ? null : (
            <Servers
              sessionId={sessionId}
              list={list}
              previews={previews}
              busy={busy}
              emptyState={false}
            />
          )
        }
        openExternal={(url) => {
          // The person's own page, its address in full in the bar above: opened at once (a failure shows a toast),
          // also where no chat is open to show the link dialog.
          void app.transcript.openLink(url);
        }}
        point={
          local && chat
            ? () => {
                setNotice({
                  sessionId,
                  text: "Select text or click an element in the preview (Escape cancels).",
                });
                void pointPreview(app, sessionId).then((outcome) => {
                  setNotice({
                    sessionId,
                    text: outcome.ok
                      ? `Added to your message: ${outcome.chip.label}`
                      : outcome.reason,
                  });
                });
              }
            : null
        }
      />
      {open && (
        <CaptureMenu
          capture={capture}
          sessionId={sessionId}
          tabId={selectedTabId}
          statusOnly
          reveal={(path) => void app.sessions?.revealPath(path)}
        />
      )}
      {notice?.sessionId === sessionId && (
        <p className="preview-focus" role="status">
          {notice.text}
        </p>
      )}
      <AgentFrame
        state={frame}
        chat={sessionTitle(entry?.session)}
        colour={colour ?? 0}
        onPause={() => void pausedTools.pause("the Vibe Work browser")}
        onResume={() => void pausedTools.resume()}
        onStop={() => void app.composer.actions?.stop(sessionId)}
        // Always, so the native page keeps its place at every turn start and end.
        reserve
      />
      {local && <Annotations browser={browser} sessionId={sessionId} controls={false} />}
      {open && <PreviewNotes preview={preview} showRefused={!stopped} />}
      <Viewport
        previews={previews}
        sessionId={sessionId}
        beforeChat={beforeChat}
        {...(webTabId ? { tabId: webTabId } : {})}
        live={open && !waiting && !stopped}
        waiting={waiting}
        paused={paused}
        stopped={stopped ? preview.url : null}
        snapshot={selected?.snapshot ?? null}
        onReload={
          webTabId
            ? () => void browser.webAction(sessionId, webTabId, "reload")
            : () => void previews.reload(sessionId)
        }
      >
        {webTabId ? null : servers}
      </Viewport>
    </div>
  );
}
