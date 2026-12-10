/**
 * Shown in the Chrome and Edge cards only when the core reports `wayland_clipboard`: a Linux Wayland session where
 * wl-copy or wl-paste is missing, so clipboard writes in a Wayland browser cannot be completed or checked. One line and
 * one "Install" button (named "Install wl-clipboard" for a screen reader); the core runs the system's own package
 * install for the fixed package through the normal system password prompt and the line goes once the tools exist.
 * Without a known package manager the core sends a plain sentence (no command) and the line shows it as text instead
 * of a button. The row's `data-setting` is its Settings search entry (`chrome-control-wayland-clipboard`,
 * `edge-control-wayland-clipboard`). Used by `YourChromeSettings`.
 */
import { Button, SettingsRow } from "../../../components/Controls";
import { TEXT } from "../../../vocabulary";
import type { ChromeControlState } from "./useChromeControl";

/** The Wayland clipboard line and its Install button. */
export function WaylandClipboardInstall({
  browser,
  chrome,
}: {
  browser: "Chrome" | "Edge";
  chrome: ChromeControlState;
}) {
  const fact = chrome.view?.waylandClipboard;
  if (fact === undefined) return null;
  return (
    <SettingsRow data-setting={`${browser.toLowerCase()}-control-wayland-clipboard`}>
      <span>
        {TEXT.browserWaylandClipboard}
        {fact.command !== undefined ? (
          <>
            {" "}
            <span>{fact.command}</span>
          </>
        ) : null}
      </span>
      {fact.command === undefined ? (
        <Button
          data-testid={`settings.${browser.toLowerCase()}-wayland-clipboard-install`}
          shape="outlined"
          aria-label={TEXT.waylandClipboardInstallName}
          disabled={chrome.busy !== null}
          onClick={() => {
            void chrome.run({ op: "installWaylandClipboard" }, "installWaylandClipboard");
          }}
        >
          {TEXT.waylandClipboardInstall}
        </Button>
      ) : null}
    </SettingsRow>
  );
}
