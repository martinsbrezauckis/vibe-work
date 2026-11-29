/**
 * The on-demand side panel: tabs (Project, Browser, Changes, Terminal), maximize, close, and a
 * resize grip. Closed by default; the width of each tab kind is remembered once dragged.
 * Depends on: AppContext, hooks, components/Icon, state/shellState, state/panelLayout.
 * Called by: Shell. Tab bodies come from the `panelTabs` registry.
 * Accessibility: the grip is a keyboard-operable separator (arrow keys resize by 24 px); each tab
 * and its close button are separate controls (no interactive element inside another).
 */
import { FilePanelTabs } from "./FilePanelTabs";
import { Tabs, Tab, TabClose } from "../../components/Tabs";
import { type KeyboardEvent, type PointerEvent, useLayoutEffect, useRef } from "react";

import { Icon } from "../../components/Icon";
import { IconButton } from "../../components/Controls";
import { useStore } from "../../state/createStore";
import { formatKeys } from "../../state/shortcuts";
import { CHAT_MIN, PANEL_MIN, RAIL_W } from "../../state/panelLayout";
import { TAB_KINDS, TAB_META, panelOf } from "../../state/shellState";
import { useProjects } from "../projects/hooks";
import { useApp } from "./AppContext";
import { TAB_ICON } from "./tabIcons";
import { useLayout, useShellState } from "./hooks";

const KEY_STEP = 24;

/** Keep partial tab groups entirely out of paint and pointer hit testing, without changing their semantics. */
function updateTabStrip(element: HTMLElement, alignEmpty = true): void {
  const edge = element.parentElement;
  if (!edge) return;
  const max = Math.max(0, element.scrollWidth - element.clientWidth);
  const left = element.scrollLeft > 1;
  const right = element.scrollLeft < max - 1;
  edge.classList.toggle("has-scroll-left", left);
  edge.classList.toggle("has-scroll-right", right);
  const bounds = element.getBoundingClientRect();
  // A group under an active fade is partial too; never leave its lone close control exposed.
  const start = bounds.left + (left ? 16 : 0);
  const end = bounds.right - (right ? 16 : 0);
  const groups = [...element.querySelectorAll<HTMLElement>(".ptab-group")].map((group) => ({
    group,
    box: group.getBoundingClientRect(),
  }));
  let whole = 0;
  for (const { group, box } of groups) {
    const clipped = box.left < start - 1 || box.right > end + 1;
    group.classList.toggle("is-edge-clipped", clipped);
    if (!clipped && box.width > 0) whole += 1;
  }
  // If two neighbors straddle both edges, a small alignment keeps the strip useful instead of blank.
  if (alignEmpty && whole === 0 && max > 1) {
    const middle = (start + end) / 2;
    const nearest = groups
      .filter(
        ({ box }) =>
          box.width > 0 &&
          box.width <= end - start + 2 &&
          box.right > bounds.left &&
          box.left < bounds.right,
      )
      .sort(
        (a, b) =>
          Math.abs((a.box.left + a.box.right) / 2 - middle) -
          Math.abs((b.box.left + b.box.right) / 2 - middle),
      )[0];
    if (nearest) {
      nearest.group.scrollIntoView({ block: "nearest", inline: "nearest" });
      updateTabStrip(element, false);
    }
  }
}

/** Reveal the whole group before painting or accepting focus on either of its separate controls. */
function revealTabGroup(element: HTMLElement, group: HTMLElement | null): void {
  group?.scrollIntoView({ block: "nearest", inline: "nearest" });
  updateTabStrip(element);
}

function revealSelectedTab(element: HTMLElement): void {
  revealTabGroup(element, element.querySelector<HTMLElement>('.ptab-group[data-selected="true"]'));
}

/** The side panel. `onDragging` tells the grid to drop its transition while the grip moves. */
export function SidePanel({ onDragging }: { onDragging: (dragging: boolean) => void }) {
  const { shell, panelTabs, files } = useApp();
  const sessionId = useShellState((s) => s.selected);
  const separate = useShellState((s) => s.openFilesIn === "tabs");
  const panel = useShellState(panelOf);
  const layout = useLayout();
  const drag = useRef(false);
  // The Projects overview covers the panel: its tab body (and a native view in it) is unmounted.
  const overview = useProjects((s) => s.open);
  // The Settings page covers the panel the same way.
  const settings = useShellState((s) => s.settings.open);
  const covered = overview || settings;
  const active = panel.open && !covered ? panel.active : null;
  const hidden = useStore(panelTabs.hidden, (h) => h);
  const remaining = TAB_KINDS.find((k) => !panel.tabs.includes(k) && !hidden.includes(k));

  const widthFor = (clientX: number) =>
    Math.max(
      PANEL_MIN,
      Math.min(window.innerWidth - clientX, window.innerWidth - RAIL_W - CHAT_MIN),
    );
  const onDown = (event: PointerEvent<HTMLDivElement>) => {
    if (active === null) return;
    drag.current = true;
    event.currentTarget.setPointerCapture(event.pointerId);
    onDragging(true);
  };
  const onMove = (event: PointerEvent<HTMLDivElement>) => {
    if (drag.current && active !== null) {
      if (layout.editorSplit) shell.actions.setEditorLayout({ width: event.clientX - RAIL_W - 48 });
      else shell.actions.setWidth(active, widthFor(event.clientX));
    }
  };
  const onUp = () => {
    drag.current = false;
    onDragging(false);
  };
  const onKey = (event: KeyboardEvent<HTMLDivElement>) => {
    if (active === null) return;
    const delta = event.key === "ArrowLeft" ? KEY_STEP : event.key === "ArrowRight" ? -KEY_STEP : 0;
    if (delta === 0) return;
    event.preventDefault();
    if (layout.editorSplit) shell.actions.setEditorLayout({ width: layout.slotWidth - delta });
    else shell.actions.setWidth(active, Math.max(PANEL_MIN, layout.panelWidth + delta));
  };

  // A tab body is a render function that returns an element; hooks live in that element's
  // component, never in the body function itself (see state/panelTabs.ts).
  const body = active === null ? null : (panelTabs.body(active)?.() ?? null);
  const tabStrip = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const element = tabStrip.current;
    const edge = element?.parentElement;
    if (!element || !edge) return;
    const update = () => {
      updateTabStrip(element);
    };
    const resize = new ResizeObserver(() => {
      // Sibling widths can change after fonts/content load without resizing the selected tab.
      revealSelectedTab(element);
      update();
    });
    const observeChildren = () => {
      resize.disconnect();
      resize.observe(element);
      for (const child of element.children) resize.observe(child, { box: "border-box" });
      revealSelectedTab(element);
      update();
    };
    const mutations = new MutationObserver(observeChildren);
    mutations.observe(element, { childList: true, subtree: true });
    const onWheel = (event: WheelEvent) => {
      if (
        event.shiftKey ||
        event.ctrlKey ||
        event.deltaX !== 0 ||
        event.deltaY === 0 ||
        element.scrollWidth <= element.clientWidth
      )
        return;
      const unit =
        event.deltaMode === WheelEvent.DOM_DELTA_LINE
          ? Number.parseFloat(getComputedStyle(element).lineHeight) || 16
          : event.deltaMode === WheelEvent.DOM_DELTA_PAGE
            ? element.clientWidth
            : 1;
      const before = element.scrollLeft;
      element.scrollLeft += event.deltaY * unit;
      // At either end, let the wheel continue scrolling the surrounding page.
      if (element.scrollLeft !== before) event.preventDefault();
    };
    const onFocusIn = (event: FocusEvent) => {
      if (!(event.target instanceof Element)) return;
      const group = event.target.closest<HTMLElement>(".ptab-group");
      if (group && element.contains(group)) revealTabGroup(element, group);
    };
    element.addEventListener("scroll", update, { passive: true });
    element.addEventListener("focusin", onFocusIn);
    // Native registration must be non-passive so a handled vertical wheel does not scroll the page too.
    element.addEventListener("wheel", onWheel, { passive: false });
    observeChildren();
    return () => {
      element.removeEventListener("scroll", update);
      element.removeEventListener("focusin", onFocusIn);
      element.removeEventListener("wheel", onWheel);
      mutations.disconnect();
      resize.disconnect();
    };
  }, []);
  useLayoutEffect(() => {
    const element = tabStrip.current;
    if (!element || active === null) return;
    revealSelectedTab(element);
  }, [active, panel.tabs, sessionId]);
  useLayoutEffect(() => {
    const element = tabStrip.current;
    if (!element || !files || sessionId === null) return;
    const fit = () => {
      const fixed = [
        ...element.querySelectorAll<HTMLElement>(".ptab-group:not(.file-panel-tab), .end"),
      ].reduce((sum, e) => sum + e.offsetWidth + 2, 0);
      const style = getComputedStyle(element);
      const padding =
        (Number.parseFloat(style.paddingLeft) || 0) + (Number.parseFloat(style.paddingRight) || 0);
      // A file tab shrinks to 92 px (short name, full path on hover); the +N button needs 44 px.
      files.workspace.capacity(
        sessionId,
        Math.max(1, Math.floor((element.clientWidth - padding - fixed - 44) / 92)),
      );
    };
    fit();
    const observer = new ResizeObserver(fit);
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, [files, sessionId, panel.tabs]);
  return (
    <section
      className="panel"
      id="panel"
      aria-label="Side panel"
      data-focus-region="panel"
      data-testid="shell.side-panel"
      tabIndex={-1}
      aria-hidden={!layout.panelOpen || covered}
    >
      <div
        data-testid="shell.side-panel-grip"
        className="grip"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize the side panel (Left or Right arrow)"
        title="Resize the side panel (Left or Right arrow)"
        aria-valuenow={layout.panelWidth}
        aria-valuemin={PANEL_MIN}
        tabIndex={layout.panelOpen && !covered ? 0 : -1}
        onPointerDown={onDown}
        onPointerMove={onMove}
        onPointerUp={onUp}
        onPointerCancel={onUp}
        onKeyDown={onKey}
      />
      <div className="panel-tabs">
        <div className="panel-tab-scroll">
          <Tabs
            data-testid="shell.side-panel-ptabs"
            variant="pill"

            aria-label="Side panel tabs"
            ref={tabStrip}
          >
            {[...panel.tabs]
              .sort((a, b) => (a === "git" ? -1 : b === "git" ? 1 : 0))
              .filter((k) => k !== "file" || !separate || files === null || sessionId === null)
              .map((kind) => (
                <span
                  data-item-id={kind}
                  key={kind}
                  className="ptab-group"
                  data-selected={kind === active}
                >
                  <Tab
                    data-testid="shell.side-panel-open-tab"
                    type="button"

                    aria-selected={kind === active}
                    data-tab={kind}
                    title={`Show ${TAB_META[kind].label} tab${kind === "terminal" ? ` (${formatKeys("Mod+`")})` : ""}`}
                    aria-label={`Show ${TAB_META[kind].label} tab${kind === "terminal" ? ` (${formatKeys("Mod+`")})` : ""}`}
                    onClick={() => {
                      shell.actions.openTab(kind);
                    }}
                  >
                    <Icon name={TAB_ICON[kind]} size={14} />
                    <span className="ptab-label">{TAB_META[kind].label}</span>
                  </Tab>
                  <TabClose
                    data-testid="shell.side-panel-close-tab"
                    type="button"

                    aria-label={`Close ${TAB_META[kind].label} tab`}
                    title={`Close ${TAB_META[kind].label} tab`}
                    onClick={() => {
                      shell.actions.closeTab(kind);
                    }}
                  >
                    <Icon name="x" size={12} />
                  </TabClose>
                </span>
              ))}
            {files !== null && sessionId !== null && panel.tabs.includes("file") && (
              <FilePanelTabs files={files} sessionId={sessionId} active={active === "file"} />
            )}
          </Tabs>
        </div>
        <span className="end">
          {remaining !== undefined && (
            <IconButton
              data-testid="shell.side-panel-open-tab-2"
              icon="plus"
              label={`Open ${TAB_META[remaining].label} tab${remaining === "terminal" ? ` (${formatKeys("Mod+`")})` : ""}`}
              title={`Open ${TAB_META[remaining].label} tab${remaining === "terminal" ? ` (${formatKeys("Mod+`")})` : ""}`}
              onClick={() => {
                shell.actions.openTab(remaining);
              }}
            />
          )}
          <IconButton
            data-testid="shell.side-panel-maximize-2"
            icon="maximize-2"
            label={
              layout.editorSplit
                ? layout.slot === "folded"
                  ? "Show chat"
                  : "Full width"
                : layout.maximized
                  ? "Restore side panel"
                  : "Maximize side panel"
            }
            title={
              layout.editorSplit
                ? layout.slot === "folded"
                  ? "Show chat"
                  : "Full width"
                : layout.maximized
                  ? "Restore side panel"
                  : "Maximize side panel"
            }
            aria-pressed={layout.maximized}
            onClick={() => {
              if (layout.editorSplit) {
                if (layout.slot === "folded") shell.actions.unfoldChat();
                else shell.actions.foldChat();
              } else shell.actions.toggleMaximized();
            }}
          />
          <IconButton
            data-testid="shell.side-panel-x"
            icon="x"
            label="Close the panel"
            title="Close the panel"
            onClick={shell.actions.closePanel}
          />
        </span>
      </div>
      <div data-testid="shell.side-panel-pbody" className="pbody" role="tabpanel">
        {body ?? <div className="empty">Nothing to show.</div>}
      </div>
    </section>
  );
}
